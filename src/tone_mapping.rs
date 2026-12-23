// RWTMO knot generation and log-gain interpolation are adapted from Skia's
// SkHdrAgtm.cpp at 3279352fdf1fbbd01a6dd024a52d3f178a6d5f07.
// Copyright 2025 Google LLC. BSD-3-Clause; see LICENSE.

use crate::{engine::Engine, state::Step};
use serde_json::Value;
use std::{
    io::{self, BufWriter, Write},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

const WHITE: u16 = 203;
const FALLBACK_PEAK: f32 = 1000.0;
const LUT_EDGE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Peak,
    White,
    Shoulder,
}

impl Setting {
    pub const ALL: [Self; 3] = [Self::Peak, Self::White, Self::Shoulder];

    pub fn label(self) -> &'static str {
        match self {
            Self::Peak => "Source peak",
            Self::White => "HDR reference white",
            Self::Shoulder => "Highlight compression",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
    pub custom: bool,
    peak: u16, // 0 = use file metadata
    white: u16,
    shoulder: u16,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            custom: false,
            peak: 0,
            white: WHITE,
            shoulder: 50,
        }
    }
}

impl Controls {
    pub fn label(self, setting: Setting) -> String {
        match setting {
            Setting::Peak if self.peak == 0 => "Auto".into(),
            Setting::Peak => format!("{} nits", self.peak),
            Setting::White => format!("{} nits", self.white),
            Setting::Shoulder => format!("{}%", self.shoulder),
        }
    }

    pub fn step(mut self, setting: Setting, step: Step) -> Option<Self> {
        let (value, stops): (&mut u16, &[u16]) = match setting {
            Setting::Peak => (
                &mut self.peak,
                &[
                    0, 250, 400, 600, 800, 1000, 1500, 2000, 3000, 4000, 6000, 10000,
                ],
            ),
            Setting::White => (
                &mut self.white,
                &[80, 100, 120, 150, 175, WHITE, 250, 300, 400],
            ),
            Setting::Shoulder => (&mut self.shoulder, &[0, 10, 20, 30, 40, 50, 60, 70, 80, 90]),
        };
        let next = match step {
            Step::Decrease => stops.iter().rfind(|&&n| n < *value),
            Step::Increase => stops.iter().find(|&&n| n > *value),
        }?;
        *value = *next;
        self.custom = true;
        Some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CurveSpec {
    headroom: f32,
    knee: f32,
}

impl CurveSpec {
    fn new(peak: f32, white: u16, shoulder: u16) -> Self {
        let headroom = (peak / f32::from(white)).log2().clamp(0.0, 6.0);
        let knee = 1.0
            - f32::from(shoulder) / 100.0 * (headroom / (FALLBACK_PEAK / 203.0).log2()).min(1.0);
        Self { headroom, knee }
    }
}

#[derive(Clone, Copy)]
struct Knot {
    x: f32,
    gain: f32,
    slope: f32,
}

struct Curve(Option<[Knot; 8]>);

impl Curve {
    fn new(spec: CurveSpec) -> Self {
        if spec.headroom == 0.0 {
            return Self(None);
        }
        let peak = spec.headroom.exp2();
        let k = spec.knee;
        // The default Skia midpoint is always inside the interval. At
        // extreme manual compression it can overshoot the endpoint, so
        // leave room for a positive dx/dt at the last knot.
        let mid_x = (0.35 + 0.65 / k).min(1.0 + 0.95 * (peak - 1.0));
        let mid_y = 0.35 * k + 0.65;
        let bx = 2.0 * (mid_x - 1.0);
        let by = 2.0 * (mid_y - k);
        let ax = 1.0 - 2.0 * mid_x + peak;
        let ay = k - 2.0 * mid_y + 1.0;
        Self(Some(std::array::from_fn(|i| {
            let t = i as f32 / 7.0;
            let x = 1.0 + t * (bx + t * ax);
            let y = k + t * (by + t * ay);
            let dx = bx + 2.0 * ax * t;
            let dy = by + 2.0 * ay * t;
            Knot {
                x,
                gain: (y / x).log2(),
                slope: if dx > 0.0 {
                    (x * dy / dx - y) / (std::f32::consts::LN_2 * x * y)
                } else {
                    // Zero manual compression gives a horizontal Bézier at
                    // y=1, with dx/dt=0 at its first endpoint.
                    -1.0 / (std::f32::consts::LN_2 * x)
                },
            }
        })))
    }

    fn scale(&self, rgb: [f32; 3]) -> [f32; 3] {
        let Some(knots) = &self.0 else { return rgb };
        let x = rgb[0].max(rgb[1]).max(rgb[2]);
        let last = knots[7];
        let gain = if x <= knots[0].x {
            knots[0].gain
        } else if x >= last.x {
            last.gain + (last.x / x).log2()
        } else {
            let hi = knots.partition_point(|k| k.x <= x);
            let (a, b) = (knots[hi - 1], knots[hi]);
            let width = b.x - a.x;
            let t = (x - a.x) / width;
            let m0 = a.slope * width;
            let m1 = b.slope * width;
            let c3 = 2.0 * (a.gain - b.gain) + m0 + m1;
            let c2 = 3.0 * (b.gain - a.gain) - 2.0 * m0 - m1;
            ((c3 * t + c2) * t + m0) * t + a.gain
        };
        let gain = gain.exp2();
        rgb.map(|v| v * gain)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HdrTransfer {
    Pq,
    Hlg,
}

impl HdrTransfer {
    fn decode(self, x: f32) -> f32 {
        match self {
            Self::Pq => {
                let p = x.powf(32.0 / 2523.0);
                ((p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p))
                    .powf(8192.0 / 1305.0)
                    * 10000.0
            }
            Self::Hlg if x <= 0.5 => x * x / 3.0,
            Self::Hlg => (((x - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0,
        }
    }
}

type Mat = [[f32; 3]; 3];
type Xy = [f32; 2];
const D65: Xy = [0.3127, 0.3290];
const CIE_C: Xy = [0.3100, 0.3160];
const D60: Xy = [0.32168, 0.33767];
const BT2020: Primaries = Primaries([[0.708, 0.292], [0.170, 0.797], [0.131, 0.046], D65]);
const BT709: Primaries = Primaries([[0.640, 0.330], [0.300, 0.600], [0.150, 0.060], D65]);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Primaries([Xy; 4]);

impl Primaries {
    fn read(name: &str) -> Option<Self> {
        let p = match name {
            "bt.2020" => BT2020,
            "bt.709" => BT709,
            "bt.470m" => Self([[0.670, 0.330], [0.210, 0.710], [0.140, 0.080], CIE_C]),
            "bt.601-525" => Self([[0.630, 0.340], [0.310, 0.595], [0.155, 0.070], D65]),
            "bt.601-625" => Self([[0.640, 0.330], [0.290, 0.600], [0.150, 0.060], D65]),
            "display-p3" => Self([[0.680, 0.320], [0.265, 0.690], [0.150, 0.060], D65]),
            "dci-p3" => Self([
                [0.680, 0.320],
                [0.265, 0.690],
                [0.150, 0.060],
                [0.314, 0.351],
            ]),
            "adobe" => Self([[0.640, 0.330], [0.210, 0.710], [0.150, 0.060], D65]),
            "apple" => Self([[0.625, 0.340], [0.280, 0.595], [0.115, 0.070], D65]),
            "prophoto" => Self([
                [0.7347, 0.2653],
                [0.1596, 0.8404],
                [0.0366, 0.0001],
                [0.3457, 0.3585],
            ]),
            "cie1931" => Self([
                [0.7347, 0.2653],
                [0.2738, 0.7174],
                [0.1666, 0.0089],
                [1.0 / 3.0; 2],
            ]),
            "v-gamut" => Self([[0.730, 0.280], [0.165, 0.840], [0.100, -0.03], D65]),
            "s-gamut" => Self([[0.730, 0.280], [0.140, 0.855], [0.100, -0.05], D65]),
            "film-c" => Self([[0.681, 0.319], [0.243, 0.692], [0.145, 0.049], CIE_C]),
            "ebu3213" => Self([[0.630, 0.340], [0.295, 0.605], [0.155, 0.077], D65]),
            "aces-ap0" => Self([[0.7347, 0.2653], [0.0, 1.0], [0.0001, -0.0770], D60]),
            "aces-ap1" => Self([[0.713, 0.293], [0.165, 0.830], [0.128, 0.044], D60]),
            _ => return None,
        };
        Some(p)
    }

    fn rgb_xyz(self) -> Mat {
        // Primary vectors use z = 1-x-y. Solve for scale factors so
        // unit RGB lands at the gamut's adopted white.
        let [[rx, ry], [gx, gy], [bx, by], white] = self.0;
        let unscaled = [
            [rx, gx, bx],
            [ry, gy, by],
            [1.0 - rx - ry, 1.0 - gx - gy, 1.0 - bx - by],
        ];
        let scale = mul_vec(inverse(unscaled), xy_white(white));
        unscaled.map(|row| std::array::from_fn(|i| row[i] * scale[i]))
    }

    fn to(self, dest: Self) -> Mat {
        const IDENTITY: Mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        const BRADFORD: Mat = [
            [0.8951, 0.2664, -0.1614],
            [-0.7502, 1.7135, 0.0367],
            [0.0389, -0.0685, 1.0296],
        ];
        if self == dest {
            return IDENTITY;
        }
        let mut src_xyz = self.rgb_xyz();
        if self.0[3] != dest.0[3] {
            let from = mul_vec(BRADFORD, xy_white(self.0[3]));
            let to = mul_vec(BRADFORD, xy_white(dest.0[3]));
            let scaled = std::array::from_fn(|r| BRADFORD[r].map(|x| x * to[r] / from[r]));
            src_xyz = mul(inverse(BRADFORD), mul(scaled, src_xyz));
        }
        mul(inverse(dest.rgb_xyz()), src_xyz)
    }
}

fn xy_white([x, y]: Xy) -> [f32; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn mul_vec(m: Mat, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| dot(row, v))
}

fn mul(a: Mat, b: Mat) -> Mat {
    a.map(|row| std::array::from_fn(|c| dot(row, [b[0][c], b[1][c], b[2][c]])))
}

fn inverse(m: Mat) -> Mat {
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let [a, b, c] = m;
    let cof = [cross(b, c), cross(c, a), cross(a, b)];
    let det = dot(a, cof[0]);
    std::array::from_fn(|r| std::array::from_fn(|c| cof[c][r] / det))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SdrTransfer {
    Srgb,
    Linear,
    Gamma(f32),
    Bt1886(f32),
    ProPhoto,
}

impl SdrTransfer {
    fn read(target: &Value) -> Option<Self> {
        match target["gamma"].as_str()? {
            "srgb" => Some(Self::Srgb),
            "linear" if positive(&target["max-luma"]).is_some_and(|n| n <= 203.0) => {
                Some(Self::Linear)
            }
            "bt.1886" => {
                let black = positive(&target["min-luma"]).unwrap_or(0.0);
                let peak = positive(&target["max-luma"]).unwrap_or(203.0);
                Some(Self::Bt1886((black / peak).clamp(0.0, 0.1)))
            }
            "gamma1.8" => Some(Self::Gamma(1.8)),
            "gamma2.0" => Some(Self::Gamma(2.0)),
            "gamma2.2" => Some(Self::Gamma(2.2)),
            "gamma2.4" => Some(Self::Gamma(2.4)),
            "gamma2.6" => Some(Self::Gamma(2.6)),
            "gamma2.8" => Some(Self::Gamma(2.8)),
            "prophoto" => Some(Self::ProPhoto),
            _ => None, // HDR, unknown, or an unmanaged/unsupported target.
        }
    }

    fn encode(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Linear => x,
            Self::Srgb if x <= 0.003_130_8 => 12.92 * x,
            Self::Srgb => 1.055 * x.powf(1.0 / 2.4) - 0.055,
            Self::Gamma(gamma) => x.powf(1.0 / gamma),
            Self::ProPhoto if x <= 1.0 / 512.0 => 16.0 * x,
            Self::ProPhoto => x.powf(1.0 / 1.8),
            Self::Bt1886(black) => {
                let lift = black.powf(1.0 / 2.4);
                ((x * (1.0 - black) + black).powf(1.0 / 2.4) - lift) / (1.0 - lift)
            }
        }
    }
}

fn positive(value: &Value) -> Option<f32> {
    let x = value.as_f64()? as f32;
    (x.is_finite() && x > 0.0).then_some(x)
}

fn source_peak(transfer: HdrTransfer, rendered: &Value, decoded: &Value) -> f32 {
    positive(&rendered["max-cll"])
        .or_else(|| positive(&decoded["max-cll"]))
        .or_else(|| {
            let raw = positive(&decoded["max-luma"]);
            // mpv fills missing `max-luma` after merging the frame with
            // container metadata. Don't treat that nominal value as MDCV.
            let inferred = match transfer {
                HdrTransfer::Pq => 10000.0,
                HdrTransfer::Hlg => FALLBACK_PEAK,
            };
            positive(&rendered["max-luma"])
                .filter(|&n| {
                    (n - inferred).abs() > 0.01
                        // libplacebo may infer its own near-zero HDR black.
                        || positive(&rendered["min-luma"]).is_some_and(|min| min > 0.000_01)
                        || rendered["prim-white-x"].is_number()
                })
                .or(raw)
        })
        .unwrap_or(FALLBACK_PEAK)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Signal {
    transfer: HdrTransfer,
    input: Primaries,
    output: Primaries,
    encode: SdrTransfer,
    peak: f32,
}

impl Signal {
    pub fn read(mpv: &Engine, track: &Value, target: &Value) -> Option<Self> {
        // Use the VO's effective frame metadata, not the decoder's
        // initial format or a peak inferred from pixel statistics.
        let source = mpv.get("video-out-params");
        let mut result = Self::from_video(&source, target, &Value::Null)?;
        if track["dolby-vision-profile"].is_number()
            || mpv.get("icc-profile-auto").as_bool() == Some(true)
            || mpv
                .get("icc-profile")
                .as_str()
                .is_some_and(|s| !s.is_empty())
        {
            return None;
        }
        if positive(&source["max-cll"]).is_none() {
            result.peak = source_peak(result.transfer, &source, &mpv.get("video-dec-params"));
        }
        Some(result)
    }

    fn from_video(source: &Value, target: &Value, decoded: &Value) -> Option<Self> {
        if source["colormatrix"].as_str() == Some("dolbyvision") {
            return None;
        }
        let transfer = match source["gamma"].as_str()? {
            "pq" => HdrTransfer::Pq,
            "hlg" => HdrTransfer::Hlg,
            _ => return None,
        };
        Some(Self {
            transfer,
            input: Primaries::read(source["primaries"].as_str()?)?,
            output: Primaries::read(target["primaries"].as_str()?)?,
            encode: SdrTransfer::read(target)?,
            peak: source_peak(transfer, source, decoded),
        })
    }

    fn key(self, controls: Controls) -> Key {
        let controls = if controls.custom {
            controls
        } else {
            Controls::default()
        };
        let peak = if controls.peak == 0 {
            self.peak
        } else {
            f32::from(controls.peak)
        };
        Key {
            transfer: self.transfer,
            input: self.input,
            output: self.output,
            encode: self.encode,
            white: controls.white,
            curve: CurveSpec::new(peak, controls.white, controls.shoulder),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    transfer: HdrTransfer,
    input: Primaries,
    output: Primaries,
    encode: SdrTransfer,
    white: u16,
    curve: CurveSpec,
}

impl Key {
    fn same_pipeline(self, other: Self) -> bool {
        self.transfer == other.transfer
            && self.input == other.input
            && self.output == other.output
            && self.encode == other.encode
    }
}

struct Conversion {
    key: Key,
    to_2020: Mat,
    from_2020: Mat,
    curve: Curve,
}

impl Conversion {
    fn new(key: Key) -> Self {
        Self {
            key,
            to_2020: key.input.to(BT2020),
            from_2020: BT2020.to(key.output),
            curve: Curve::new(key.curve),
        }
    }

    fn pixel(&self, decoded: [f32; 3]) -> [f32; 3] {
        let mut rgb = mul_vec(self.to_2020, decoded);
        let mut scale = 1.0 / f32::from(self.key.white);
        if self.key.transfer == HdrTransfer::Hlg {
            // BT.2100 reference OOTF: gamma 1.2 at 1000 cd/m².
            let y = dot([0.2627, 0.6780, 0.0593], rgb).max(0.0);
            scale *= 1000.0 * y.powf(0.2);
        }
        rgb = self.curve.scale(rgb.map(|x| x * scale));
        mul_vec(self.from_2020, rgb).map(|x| self.key.encode.encode(x))
    }

    fn nodes(&self) -> impl Iterator<Item = [f32; 3]> + '_ {
        // .cube has red as the fastest-changing axis.
        let axis: [f32; LUT_EDGE] =
            std::array::from_fn(|i| self.key.transfer.decode(i as f32 / (LUT_EDGE - 1) as f32));
        (0..LUT_EDGE.pow(3)).map(move |i| {
            self.pixel([
                axis[i % LUT_EDGE],
                axis[i / LUT_EDGE % LUT_EDGE],
                axis[i / (LUT_EDGE * LUT_EDGE)],
            ])
        })
    }

    fn write_lut(key: Key) -> io::Result<NamedTempFile> {
        let lut = tempfile::Builder::new()
            .prefix("coffee-rwtmo-")
            .suffix(".cube")
            .tempfile()?;
        let mut out = BufWriter::new(lut.as_file());
        writeln!(out, "TITLE \"Coffee RWTMO\"\nLUT_3D_SIZE {LUT_EDGE}")?;
        for rgb in Self::new(key).nodes() {
            out.write_all(&cube_row(rgb))?;
        }
        out.flush()?;
        drop(out);
        Ok(lut)
    }
}

fn cube_row(rgb: [f32; 3]) -> [u8; 30] {
    // These values are in [0, 1]. Serialize the same seven decimal places as
    // {:.7} without invoking the general float formatter 786,432 times.
    let mut row = *b"0.0000000 0.0000000 0.0000000\n";
    for (value, field) in rgb.into_iter().zip(row.chunks_exact_mut(10)) {
        debug_assert!((0.0..=1.0).contains(&value));
        let mut digits = (f64::from(value) * 10_000_000.0).round_ties_even() as u32;
        for digit in field[2..9].iter_mut().rev() {
            *digit = b'0' + (digits % 10) as u8;
            digits /= 10;
        }
        field[0] = b'0' + digits as u8;
    }
    row
}

type Finished = Receiver<io::Result<NamedTempFile>>;

#[derive(Default)]
pub struct Renderer {
    // Failed settings are not retried every frame. A different effective key
    // (or reopening HDR playback) can start a new attempt.
    requested: Option<Key>,
    applied: Option<Key>,
    pending: Option<(Key, Finished)>,
    cache: Option<(Key, NamedTempFile)>,
    sdr_output: Option<(String, Instant)>,
}

impl Renderer {
    pub fn update(
        &mut self,
        mpv: &Engine,
        signal: Option<Signal>,
        controls: Controls,
    ) -> Result<(), String> {
        let key = signal.map(|s| s.key(controls));
        if self
            .applied
            .is_some_and(|old| !key.is_some_and(|next| old.same_pipeline(next)))
        {
            mpv.set("lut", "")?;
            self.applied = None;
        }
        if key.is_some() && self.sdr_output.is_none() {
            // gpu-next normally treats an sRGB swapchain as a pure power
            // 2.2 target. Request its piecewise sRGB interpretation for HDR
            // conversion, while leaving the default input behavior alone.
            let option = "treat-srgb-as-power22";
            let previous = mpv.get(option).as_str().unwrap_or("auto").to_owned();
            mpv.set(option, "input")?;
            self.sdr_output = Some((previous, Instant::now()));
            return Ok(());
        }
        if key.is_none()
            && let Some((previous, _)) = &self.sdr_output
        {
            mpv.set("treat-srgb-as-power22", previous)?;
            self.sdr_output = None;
        }
        // Let the swapchain report the new effective transfer before
        // choosing a LUT. True gamma 2.2 targets still report gamma2.2.
        if self
            .sdr_output
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() < Duration::from_millis(300))
        {
            return Ok(());
        }
        let mut change = self.requested != key;
        self.requested = key;

        if let Some((done, rx)) = &self.pending {
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(io::Error::other("LUT worker exited"))),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                let done = *done;
                self.pending = None;
                if key == Some(done) {
                    self.cache = Some((
                        done,
                        result.map_err(|e| format!("Could not prepare HDR mapping: {e}"))?,
                    ));
                } else {
                    change = true;
                }
            }
        }

        let Some(key) = key else { return Ok(()) };
        if self.applied == Some(key) {
            return Ok(());
        }
        if let Some((cached, file)) = &self.cache
            && *cached == key
        {
            // gpu-next has already normalized range and applied the Y′CbCr
            // matrix. This GPU LUT replaces the source-to-target color map
            // (including its transfer encode), not the sampler or OSD.
            mpv.set("lut-type", "conversion")?;
            mpv.set("lut", &file.path().to_string_lossy())?;
            self.applied = Some(key);
        } else if change && self.pending.is_none() {
            self.start(key)?;
        }
        Ok(())
    }

    fn start(&mut self, key: Key) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("coffee-hdr-lut".into())
            .spawn(move || {
                let _ = tx.send(Conversion::write_lut(key));
            })
            .map_err(|e| format!("Could not start HDR mapping: {e}"))?;
        self.pending = Some((key, rx));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cube_rows_preserve_the_previous_decimal_encoding() {
        for i in 0..=1000 {
            let r = i as f32 / 1000.0;
            let g = r.powf(2.2);
            let b = 1.0 - r;
            assert_eq!(
                cube_row([r, g, b]),
                format!("{r:.7} {g:.7} {b:.7}\n").as_bytes()
            );
        }
    }

    fn near(a: f32, b: f32, epsilon: f32) {
        assert!((a - b).abs() <= epsilon, "{a} != {b} (±{epsilon})");
    }

    fn signal(transfer: HdrTransfer) -> Signal {
        Signal {
            transfer,
            input: BT2020,
            output: BT709,
            encode: SdrTransfer::Srgb,
            peak: FALLBACK_PEAK,
        }
    }

    #[test]
    fn skia_curve_anchors_and_one_gain_for_saturated_pixels() {
        let curve = Curve::new(CurveSpec::new(1000.0, WHITE, 50));
        assert_eq!(curve.scale([0.0; 3]), [0.0; 3]);
        assert_eq!(curve.scale([1.0; 3]), [0.5; 3]);
        near(curve.scale([1000.0 / 203.0; 3])[0], 1.0, 1e-6);
        near(curve.scale([50.0; 3])[0], 1.0, 1e-6);
        let [r, g, b] = curve.scale([2.0, 1.0, 0.25]);
        assert!(r > 0.5 && r < 1.0);
        near(g, r / 2.0, 1e-7);
        near(b, r / 8.0, 1e-7);
        assert_eq!(
            Curve::new(CurveSpec::new(203.0, WHITE, 50)).scale([2.0, 1.0, 0.25]),
            [2.0, 1.0, 0.25]
        );
        let identity_signal = Signal {
            peak: 100.0,
            ..signal(HdrTransfer::Pq)
        };
        let converter = Conversion::new(identity_signal.key(Controls::default()));
        let color = [36.0, 20.0, 16.0];
        let [r, g, b] = converter.pixel(color);
        assert!(r > g && g > b);
        assert_ne!(r, SdrTransfer::Srgb.encode(color[0] / 203.0));
    }

    #[test]
    fn reads_static_peak_and_ignores_inferred_or_average_values() {
        let peak =
            |rendered: Value, decoded: Value| source_peak(HdrTransfer::Pq, &rendered, &decoded);
        assert_eq!(
            peak(json!({"max-cll": 600, "max-luma": 4000}), Value::Null),
            600.0
        );
        assert_eq!(
            peak(json!({"max-cll": 0, "max-luma": 4000}), Value::Null),
            4000.0
        );
        assert_eq!(
            peak(json!({"max-luma": 10000, "max-fall": 650}), Value::Null),
            1000.0
        );
        assert_eq!(
            peak(json!({"max-luma": 10000, "min-luma": 1e-6}), Value::Null),
            1000.0
        );
        assert_eq!(
            peak(json!({"max-luma": 10000, "min-luma": 0.005}), Value::Null),
            10000.0
        );
        assert_eq!(
            peak(json!({"max-luma": 10000}), json!({"max-luma": 10000})),
            10000.0
        );
        assert_eq!(
            peak(json!({"max-cll": 0, "max-luma": 0}), Value::Null),
            1000.0
        );
        assert_eq!(peak(Value::Null, Value::Null), 1000.0);
        assert_eq!(
            peak(json!({"max-luma": 10000}), json!({"max-cll": 840})),
            840.0
        );
    }

    #[test]
    fn hlg_uses_reference_ootf_before_the_curve() {
        let conversion = Conversion::new(signal(HdrTransfer::Hlg).key(Controls::default()));
        let mid = HdrTransfer::Hlg.decode(0.5);
        near(mid, 1.0 / 12.0, 1e-6);
        let expected = SdrTransfer::Srgb.encode(0.5 * 1000.0 * mid.powf(1.2) / 203.0);
        for channel in conversion.pixel([mid; 3]) {
            near(channel, expected, 2e-6);
        }
        let white = HdrTransfer::Hlg.decode(1.0);
        near(conversion.pixel([white; 3])[1], 1.0, 2e-6);
    }

    #[test]
    fn gamut_matrices_preserve_neutrals_and_convert_saturated_bt2020() {
        let red = mul_vec(BT2020.to(BT709), [1.0, 0.0, 0.0]);
        for (channel, expected) in red.into_iter().zip([1.66049, -0.12455, -0.01815]) {
            near(channel, expected, 2e-5);
        }
        for name in ["dci-p3", "prophoto", "film-c", "aces-ap0"] {
            let p = Primaries::read(name).unwrap();
            for matrix in [p.to(BT2020), BT2020.to(p)] {
                for channel in mul_vec(matrix, [0.5; 3]) {
                    near(channel, 0.5, 2e-6);
                }
            }
        }
    }

    #[test]
    fn manual_curve_has_ordered_knots_at_extreme_settings() {
        for peak in [204.0, 250.0, 600.0, 1000.0, 1500.0, 10000.0] {
            for shoulder in [0, 50, 90] {
                let curve = Curve::new(CurveSpec::new(peak, WHITE, shoulder));
                let knots = curve.0.unwrap();
                assert!(knots.windows(2).all(|pair| pair[0].x < pair[1].x));
                assert!(knots.iter().all(|k| k.slope.is_finite()));
                near(curve.scale([knots[7].x; 3])[1], 1.0, 1e-6);
            }
        }
    }

    #[test]
    fn renderer_needs_hdr_input_and_a_known_sdr_target() {
        let sdr = json!({"gamma": "srgb", "primaries": "bt.709"});
        let hdr = json!({"gamma": "pq", "primaries": "bt.2020"});
        assert!(Signal::from_video(&sdr, &sdr, &Value::Null).is_none());
        assert!(Signal::from_video(&hdr, &hdr, &Value::Null).is_none());
        assert!(Signal::from_video(&hdr, &Value::Null, &Value::Null).is_none());
        assert!(Signal::from_video(&hdr, &sdr, &Value::Null).is_some());
        let dovi = json!({"gamma": "pq", "primaries": "bt.2020", "colormatrix": "dolbyvision"});
        assert!(Signal::from_video(&dovi, &sdr, &Value::Null).is_none());
        let settings = Controls::default();
        let custom = settings.step(Setting::Peak, Step::Increase).unwrap();
        assert!(custom.custom);
        assert_ne!(
            signal(HdrTransfer::Pq).key(settings),
            signal(HdrTransfer::Pq).key(custom)
        );
    }

    fn tetrahedral(nodes: &[[f32; 3]], rgb: [f32; 3]) -> [f32; 3] {
        let p = rgb.map(|x| x * (LUT_EDGE - 1) as f32);
        let mut index = p.map(|x| (x as usize).min(LUT_EDGE - 2));
        let f: [f32; 3] = std::array::from_fn(|i| p[i] - index[i] as f32);
        let mut order = [0, 1, 2];
        order.sort_by(|&a, &b| f[b].total_cmp(&f[a]));
        let get = |[r, g, b]: [usize; 3]| nodes[r + LUT_EDGE * (g + LUT_EDGE * b)];
        let mut prev = get(index);
        let mut out: [f32; 3] = prev;
        for i in order {
            index[i] += 1;
            let next: [f32; 3] = get(index);
            for c in 0..3 {
                out[c] += f[i] * (next[c] - prev[c]);
            }
            prev = next;
        }
        out
    }

    #[test]
    fn gpu_lut_interpolation_matches_reference_and_chrome_grayscale() {
        for transfer in [HdrTransfer::Pq, HdrTransfer::Hlg] {
            let conv = Conversion::new(signal(transfer).key(Controls::default()));
            let nodes: Vec<_> = conv.nodes().collect();
            for rgb in [
                [0.612, 0.425, 0.591],
                [0.530, 0.260, 0.455],
                [0.411, 0.550, 0.337],
                [0.0; 3],
            ] {
                let exact = conv.pixel(rgb.map(|x| transfer.decode(x)));
                for (actual, expected) in tetrahedral(&nodes, rgb).into_iter().zip(exact) {
                    near(actual * 255.0, expected * 255.0, 2.0);
                }
            }
            if transfer == HdrTransfer::Pq {
                for (y, expected) in [64, 450, 509, 573, 636, 723, 789]
                    .into_iter()
                    .zip([0, 98, 135, 186, 222, 254, 255])
                {
                    let x = (y - 64) as f32 / 876.0;
                    let exact = conv.pixel([transfer.decode(x); 3])[1];
                    let lut = tetrahedral(&nodes, [x; 3])[1];
                    near(lut * 255.0, exact * 255.0, 2.0);
                    near(lut * 255.0, expected as f32, 2.0);
                }
            }
        }
    }
}
