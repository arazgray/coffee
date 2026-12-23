use crate::engine::Engine;
use ash::vk;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DecodeChoice {
    #[default]
    Auto,
    Gpu(usize),
    Software,
}

enum Backend {
    Vaapi { device: PathBuf, direct: bool },
    Nvdec,
}

pub struct DecoderGpu {
    key: String,
    pub name: String,
    backend: Backend,
}

#[derive(Default)]
pub struct Devices {
    pub renderer: Option<String>,
    pub decoders: Vec<DecoderGpu>,
    prefer_vaapi: bool,
}

struct VulkanGpu {
    name: String,
    vendor: u32,
    id: u32,
    kind: vk::PhysicalDeviceType,
    vulkan_video: bool,
}

fn vulkan_gpus() -> Vec<VulkanGpu> {
    // Only query the identity fields Coffee needs. vulkaninfo also probes
    // presentation surfaces, queues, extensions and driver capabilities.
    unsafe {
        let Ok(loader) = ash::Entry::load() else {
            return Vec::new();
        };
        let Ok(instance) = loader.create_instance(&vk::InstanceCreateInfo::default(), None) else {
            return Vec::new();
        };
        let devices = instance
            .enumerate_physical_devices()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|device| {
                let props = instance.get_physical_device_properties(device);
                let vulkan_video = instance
                    .enumerate_device_extension_properties(device)
                    .is_ok_and(|extensions| {
                        extensions.iter().any(|ext| {
                            ext.extension_name_as_c_str().ok()
                                == Some(vk::KHR_VIDEO_DECODE_QUEUE_NAME)
                        })
                    });
                Some(VulkanGpu {
                    name: props
                        .device_name_as_c_str()
                        .ok()?
                        .to_string_lossy()
                        .into_owned(),
                    vendor: props.vendor_id,
                    id: props.device_id,
                    kind: props.device_type,
                    vulkan_video,
                })
            })
            .collect();
        instance.destroy_instance(None);
        devices
    }
}

fn pci_id(device: &Path) -> Option<(u32, u32)> {
    let read = |name| {
        let value = fs::read_to_string(device.join(name)).ok()?;
        u32::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok()
    };
    Some((read("vendor")?, read("device")?))
}

fn display_gpu(drm: &Path, gpus: &[VulkanGpu]) -> Option<String> {
    let mut outputs: Vec<_> = fs::read_dir(drm)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let label = entry.file_name().into_string().ok()?;
            let (card, connector) = label.split_once('-')?;
            let path = entry.path();
            if fs::read_to_string(path.join("status")).ok()?.trim() != "connected"
                || fs::read_to_string(path.join("enabled")).ok()?.trim() != "enabled"
            {
                return None;
            }
            let (vendor, id) = pci_id(&drm.join(card).join("device"))?;
            let external = !connector.starts_with("eDP") && !connector.starts_with("LVDS");
            Some((external, vendor, id))
        })
        .collect();
    outputs.sort();
    outputs
        .iter()
        .find_map(|&(_, vendor, id)| gpus.iter().find(|g| g.vendor == vendor && g.id == id))
        .map(|gpu| gpu.name.clone())
}

impl Devices {
    pub fn preparation_device(&self) -> Option<PathBuf> {
        self.decoders.iter().find_map(|gpu| match &gpu.backend {
            Backend::Vaapi { device, .. } => Some(device.clone()),
            Backend::Nvdec => None,
        })
    }

    pub fn discover() -> Self {
        let gpus = vulkan_gpus();
        let drm = Path::new("/sys/class/drm");
        let wayland = env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty());
        let display = display_gpu(drm, &gpus);
        let renderer = if !wayland {
            None
        } else {
            match env::var("KAHVE_VULKAN_DEVICE") {
                Ok(device) => (!device.is_empty()).then_some(device),
                Err(_) => display.clone(),
            }
        };
        let mut render_nodes = fs::read_dir(drm)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        render_nodes.sort();
        let mut decoders = Vec::new();
        let mut nvidia = Vec::new();
        for path in render_nodes {
            let device = path.join("device");
            let Some((vendor, id)) = pci_id(&device) else {
                continue;
            };
            let pci = fs::canonicalize(&device)
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));
            let gpu = gpus.iter().find(|g| g.vendor == vendor && g.id == id);
            let node = path.file_name().unwrap().to_string_lossy();
            let key = pci.as_deref().unwrap_or(&node);
            if vendor == 0x10de {
                nvidia.push(gpu.map_or("NVIDIA dedicated GPU", |g| &g.name).to_owned());
                continue;
            }
            let brand = match vendor {
                0x8086 => "Intel GPU",
                0x1002 => "AMD GPU",
                _ => continue,
            };
            let name = gpu.map_or(brand, |g| &g.name);
            let role = match gpu.map(|g| g.kind) {
                Some(vk::PhysicalDeviceType::INTEGRATED_GPU) => "Integrated · ",
                Some(vk::PhysicalDeviceType::DISCRETE_GPU) => "Dedicated · ",
                _ => "",
            };
            let direct = wayland
                && gpu.is_some_and(|g| {
                    renderer.as_deref() == Some(g.name.as_str())
                        && gpus.iter().filter(|other| other.name == g.name).count() == 1
                });
            decoders.push(DecoderGpu {
                key: format!("vaapi:{key}"),
                name: if gpu.is_some() {
                    format!("{role}{name}")
                } else {
                    format!("{name} · {node}")
                },
                backend: Backend::Vaapi {
                    device: Path::new("/dev/dri").join(node.as_ref()),
                    direct,
                },
            });
        }
        if !nvidia.is_empty() || gpus.iter().any(|g| g.vendor == 0x10de) {
            let name = if nvidia.len() == 1 {
                format!("Dedicated · {}", nvidia[0])
            } else {
                "Dedicated · NVIDIA (driver default)".into()
            };
            decoders.push(DecoderGpu {
                key: "nvdec".into(),
                name,
                backend: Backend::Nvdec,
            });
        }
        // On a known Intel/AMD display GPU without Vulkan Video, begin with
        // VA-API instead of repeatedly probing unsupported decode backends.
        // Leave the full auto fallback available for other codecs/drivers.
        let preferred = renderer.as_ref().or(display.as_ref());
        let prefer_vaapi = preferred.is_some_and(|name| {
            gpus.iter().any(|gpu| {
                &gpu.name == name && matches!(gpu.vendor, 0x8086 | 0x1002) && !gpu.vulkan_video
            })
        });
        Self {
            renderer,
            decoders,
            prefer_vaapi,
        }
    }

    pub fn automatic_hwdec(&self) -> &'static str {
        if self.prefer_vaapi {
            "vaapi,vaapi-copy,auto-safe"
        } else {
            "auto-safe"
        }
    }

    pub fn apply(&self, mpv: &Engine, choice: DecodeChoice) -> Result<(), String> {
        let mode = match choice {
            DecodeChoice::Auto => self.automatic_hwdec(),
            DecodeChoice::Software => "no",
            DecodeChoice::Gpu(i) => match &self
                .decoders
                .get(i)
                .ok_or("Decoder GPU is unavailable")?
                .backend
            {
                Backend::Vaapi { device, direct } => {
                    mpv.set("vaapi-device", &device.to_string_lossy())?;
                    if *direct {
                        "vaapi,vaapi-copy"
                    } else {
                        "vaapi-copy"
                    }
                }
                // Decode with NVIDIA while leaving the Wayland renderer on
                // the display GPU; nvdec-copy avoids cross-GPU interop.
                Backend::Nvdec => "nvdec-copy",
            },
        };
        mpv.set("hwdec", mode)
    }

    pub fn saved(&self) -> DecodeChoice {
        let Some(setting) = config_file().and_then(|p| fs::read_to_string(p).ok()) else {
            return DecodeChoice::Auto;
        };
        match setting.trim() {
            "software" => DecodeChoice::Software,
            key => self
                .decoders
                .iter()
                .position(|d| d.key == key)
                .map_or(DecodeChoice::Auto, DecodeChoice::Gpu),
        }
    }

    pub fn save(&self, choice: DecodeChoice) -> std::io::Result<()> {
        let Some(path) = config_file() else {
            return Ok(());
        };
        let key = match choice {
            DecodeChoice::Auto => "auto",
            DecodeChoice::Software => "software",
            DecodeChoice::Gpu(i) => &self.decoders[i].key,
        };
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, format!("{key}\n"))
    }
}

fn config_file() -> Option<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("kahve-native").join("decoder"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_gpu_driving_the_connected_internal_display() {
        let tmp = tempfile::tempdir().unwrap();
        let drm = tmp.path();
        for (card, output, vendor, id) in [
            ("card0", "DP-1", "0x10de", "0x1d10"),
            ("card1", "eDP-1", "0x8086", "0x5917"),
        ] {
            let device = drm.join(card).join("device");
            fs::create_dir_all(&device).unwrap();
            fs::write(device.join("vendor"), vendor).unwrap();
            fs::write(device.join("device"), id).unwrap();
            let output = drm.join(format!("{card}-{output}"));
            fs::create_dir_all(&output).unwrap();
            fs::write(output.join("status"), "connected\n").unwrap();
            fs::write(output.join("enabled"), "enabled\n").unwrap();
        }
        let gpus = [
            VulkanGpu {
                name: "Discrete".into(),
                vendor: 0x10de,
                id: 0x1d10,
                kind: vk::PhysicalDeviceType::DISCRETE_GPU,
                vulkan_video: false,
            },
            VulkanGpu {
                name: "Integrated".into(),
                vendor: 0x8086,
                id: 0x5917,
                kind: vk::PhysicalDeviceType::INTEGRATED_GPU,
                vulkan_video: false,
            },
        ];
        assert_eq!(display_gpu(drm, &gpus).as_deref(), Some("Integrated"));
    }
}
