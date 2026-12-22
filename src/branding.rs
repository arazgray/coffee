use crate::{crop::Bounds, engine::Engine};
use std::{io::Cursor, sync::OnceLock};

const OVERLAY: &str = "5";

struct Icon {
    size: (usize, usize),
    bgra: Vec<u8>,
    #[cfg(target_os = "linux")]
    net_wm_icon: Vec<u32>,
}

fn icon() -> &'static Icon {
    static ICON: OnceLock<Icon> = OnceLock::new();
    ICON.get_or_init(|| {
        let mut png = png::Decoder::new(Cursor::new(include_bytes!("../assets/icon-128.png")))
            .read_info()
            .expect("bundled Coffee icon");
        let mut bgra = vec![0; png.output_buffer_size().unwrap()];
        let info = png.next_frame(&mut bgra).expect("Coffee icon pixels");
        assert_eq!(
            (info.color_type, info.bit_depth),
            (png::ColorType::Rgba, png::BitDepth::Eight)
        );
        #[cfg(target_os = "linux")]
        let mut net_wm_icon = vec![info.width, info.height];
        for pixel in bgra.chunks_exact_mut(4) {
            let [r, g, b, a] = [pixel[0], pixel[1], pixel[2], pixel[3]];
            #[cfg(target_os = "linux")]
            net_wm_icon.push(u32::from_be_bytes([a, r, g, b]));
            // libmpv expects premultiplied BGRA; X11 wants straight ARGB.
            let premultiply = |c| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            pixel.copy_from_slice(&[premultiply(b), premultiply(g), premultiply(r), a]);
        }
        Icon {
            size: (info.width as usize, info.height as usize),
            bgra,
            #[cfg(target_os = "linux")]
            net_wm_icon,
        }
    })
}

#[derive(Default)]
pub struct Overlay(Option<Bounds>);

impl Overlay {
    pub fn show(&mut self, mpv: &Engine, bounds: Option<Bounds>) {
        if self.0 == bounds {
            return;
        }
        if let Some(bounds) = bounds {
            let icon = icon();
            if mpv.bitmap_overlay(OVERLAY, icon.size, &icon.bgra, bounds) {
                self.0 = Some(bounds);
                return;
            }
        }
        if self.0.take().is_some() {
            let _ = mpv.command(&["overlay-remove", OVERLAY]);
        }
    }
}

#[cfg(target_os = "linux")]
pub fn set_x11_icon(window: u32) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::{
        protocol::xproto::{AtomEnum, ConnectionExt, PropMode},
        wrapper::ConnectionExt as _,
    };
    let (conn, _) = x11rb::connect(None)?;
    let property = conn.intern_atom(false, b"_NET_WM_ICON")?.reply()?.atom;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        property,
        AtomEnum::CARDINAL,
        &icon().net_wm_icon,
    )?
    .check()?;
    Ok(())
}
