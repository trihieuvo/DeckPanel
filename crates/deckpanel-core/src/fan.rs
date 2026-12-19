//! Custom fan curves (`asus_custom_fan_curve`).

use std::{
    fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

use serde::{Deserialize, Serialize};

use crate::Sysfs;

pub const FAN_TEMPS: [u8; 8] = [35, 45, 55, 65, 75, 80, 85, 90];
/// Never let a DeckPanel-written curve stop the fan completely.
pub const FAN_MIN_PCT: u8 = 10;
pub const FAN_QUIET_PCT: [u8; 8] = [10, 10, 18, 28, 45, 60, 78, 95];
pub const FAN_COOL_PCT: [u8; 8] = [20, 30, 45, 60, 75, 85, 95, 100];
pub const FAN_CUSTOM_PCT: [u8; 8] = [10, 18, 28, 42, 58, 72, 85, 100];

pub fn fan_points_from_pct(pct: [u8; 8]) -> [(u8, u8); 8] {
    std::array::from_fn(|i| (FAN_TEMPS[i], pct[i]))
}

pub fn default_fan_custom_points() -> [(u8, u8); 8] {
    fan_points_from_pct(FAN_CUSTOM_PCT)
}

/// Lower percentage required by the hard thermal safety floor at `temp` °C.
/// Every temperature keeps the fan at least at [`FAN_MIN_PCT`].
pub fn fan_safety_floor(temp: u8) -> u8 {
    if temp >= 95 {
        100
    } else if temp >= 90 {
        80
    } else if temp >= 80 {
        55
    } else if temp >= 70 {
        30
    } else {
        FAN_MIN_PCT
    }
}

/// Clamps a curve into the safe envelope: temperatures are 30..=95, non-decreasing,
/// with `85 <= last <= 95`; percentages are non-decreasing, stay within
/// 0..=100, and keep the EC-interpolated curve (endpoints held) at or above
/// [`fan_safety_floor`] (and therefore at least [`FAN_MIN_PCT`]) for every
/// integer temperature from 30 to 100 °C.
pub fn enforce_fan_safety(points: [(u8, u8); 8]) -> [(u8, u8); 8] {
    let mut temps = [0u8; 8];
    let mut last_temp = 30u8;
    for (i, (temp, _)) in points.iter().enumerate() {
        let temp = (*temp).clamp(30, 95).max(last_temp);
        last_temp = temp;
        temps[i] = temp;
    }
    temps[7] = temps[7].max(85);

    let mut pcts = [0u8; 8];
    let mut last_pct = FAN_MIN_PCT;
    for (i, (_, pct)) in points.iter().enumerate() {
        let pct = (*pct)
            .min(100)
            .max(fan_safety_floor(temps[i]))
            .max(last_pct);
        last_pct = pct;
        pcts[i] = pct;
    }
    // The last point is held from its temperature through 100 °C, and
    // 95 °C requires 100 %, so the final point must always be 100 %.
    pcts[7] = 100;

    // Work backwards: with the right endpoint fixed, raise the left endpoint
    // until every integer temperature in the segment meets the floor under
    // linear interpolation. Non-decreasing rounding is exact integer math.
    for i in (0..7).rev() {
        let t0 = i32::from(temps[i]);
        let t1 = i32::from(temps[i + 1]);
        let p1 = i64::from(pcts[i + 1]);
        let mut need = i64::from(pcts[i]);
        if t1 > t0 {
            let dt = i64::from(t1 - t0);
            for t in t0..t1 {
                let floor = i64::from(fan_safety_floor(t as u8));
                let left = i64::from(t1 - t);
                let right = i64::from(t - t0);
                let numerator = floor * dt - right * p1;
                if numerator > 0 {
                    let required = (numerator + left - 1) / left;
                    need = need.max(required);
                }
            }
        }
        pcts[i] = need.clamp(0, i64::from(pcts[i + 1])) as u8;
    }
    // Equal temperatures are evaluated at the shared temperature; keep their
    // percentages equal so either EC lookup gives the same safe value.
    for i in (0..7).rev() {
        if temps[i] == temps[i + 1] {
            pcts[i] = pcts[i + 1];
        }
    }

    std::array::from_fn(|i| (temps[i], pcts[i]))
}

/// Value of the piecewise-linear EC curve at `temp` °C, holding the first and
/// last points beyond their temperature range.
pub fn fan_curve_pct(points: [(u8, u8); 8], temp: u8) -> f32 {
    if temp <= points[0].0 {
        return f32::from(points[0].1);
    }
    for pair in points.windows(2) {
        let (t0, p0) = pair[0];
        let (t1, p1) = pair[1];
        if temp <= t1 {
            if t1 == t0 {
                return f32::from(p1);
            }
            let ratio = f32::from(temp - t0) / f32::from(t1 - t0);
            return f32::from(p0) + f32::from(p1 - p0) * ratio;
        }
    }
    f32::from(points[7].1)
}

pub fn fan_pct_to_pwm(pct: u8) -> u8 {
    let pct = u32::from(pct.min(100));
    ((pct * 255 + 50) / 100) as u8
}

pub fn fan_pwm_to_pct(pwm: u8) -> u8 {
    let pwm = u32::from(pwm);
    ((pwm * 100 + 127) / 255).min(100) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FanMode {
    #[default]
    Auto,
    Quiet,
    Cool,
    Custom,
}

impl FanMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Quiet, Self::Cool, Self::Custom];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Quiet => "quiet",
            Self::Cool => "cool",
            Self::Custom => "custom",
        }
    }

    /// Points written to the hardware for this mode; `Auto` leaves firmware control.
    pub fn points(self, custom: [(u8, u8); 8]) -> Option<[(u8, u8); 8]> {
        match self {
            Self::Auto => None,
            Self::Quiet => Some(enforce_fan_safety(fan_points_from_pct(FAN_QUIET_PCT))),
            Self::Cool => Some(enforce_fan_safety(fan_points_from_pct(FAN_COOL_PCT))),
            Self::Custom => Some(enforce_fan_safety(custom)),
        }
    }
}

impl FromStr for FanMode {
    type Err = io::Error;

    fn from_str(s: &str) -> io::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == s.trim())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown fan mode: {s}"),
                )
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanConfig {
    #[serde(default)]
    pub mode: FanMode,
    #[serde(default = "default_fan_custom_points")]
    pub custom: [(u8, u8); 8],
}

impl Default for FanConfig {
    fn default() -> Self {
        Self {
            mode: FanMode::Auto,
            custom: default_fan_custom_points(),
        }
    }
}

impl FanConfig {
    pub fn points(&self) -> Option<[(u8, u8); 8]> {
        self.mode.points(self.custom)
    }

    pub fn sanitize(&mut self) {
        self.custom = enforce_fan_safety(self.custom);
    }
}

const FAN_HWMON_NAME: &str = "asus_custom_fan_curve";

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn write_point(path: &Path, value: u8) -> io::Result<()> {
    fs::write(path, format!("{value}\n"))
}

impl Sysfs {
    fn fan_curve_dir(&self) -> Option<PathBuf> {
        let entries = fs::read_dir(self.root.join("class/hwmon")).ok()?;
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        dirs.into_iter()
            .find(|dir| read_trimmed(&dir.join("name")).as_deref() == Some(FAN_HWMON_NAME))
    }

    pub fn has_fan_curve(&self) -> bool {
        self.fan_curve_dir().is_some()
    }

    fn fan_channels(dir: &Path) -> io::Result<Vec<String>> {
        let entries = fs::read_dir(dir)?;
        let mut channels: Vec<(u32, String)> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let rest = name.strip_prefix("pwm")?.strip_suffix("_enable")?;
                if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let index = rest.parse::<u32>().ok()?;
                Some((index, name.strip_suffix("_enable")?.to_owned()))
            })
            .collect();
        channels.sort();
        Ok(channels.into_iter().map(|(_, channel)| channel).collect())
    }

    fn fan_channels_or_error(&self, dir: &Path) -> io::Result<Vec<String>> {
        let channels = Self::fan_channels(dir)?;
        if channels.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no pwm*_enable channel under asus_custom_fan_curve",
            ));
        }
        Ok(channels)
    }

    fn missing_fan_dir() -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            "hwmon asus_custom_fan_curve not found",
        )
    }

    /// Reads the current eight points from the first channel.
    pub fn fan_points(&self) -> io::Result<[(u8, u8); 8]> {
        let dir = self.fan_curve_dir().ok_or_else(Self::missing_fan_dir)?;
        let channels = self.fan_channels_or_error(&dir)?;
        let channel = &channels[0];
        let mut points = [(0u8, 0u8); 8];
        for (i, point) in points.iter_mut().enumerate() {
            let n = i + 1;
            let temp_path = dir.join(format!("{channel}_auto_point{n}_temp"));
            let pwm_path = dir.join(format!("{channel}_auto_point{n}_pwm"));
            let temp = read_trimmed(&temp_path)
                .and_then(|s| s.parse::<u8>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid fan point in {}", temp_path.display()),
                    )
                })?;
            let pwm = read_trimmed(&pwm_path)
                .and_then(|s| s.parse::<u8>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid fan point in {}", pwm_path.display()),
                    )
                })?;
            *point = (temp, fan_pwm_to_pct(pwm));
        }
        Ok(points)
    }

    fn disable_channels(dir: &Path, channels: &[String]) -> io::Result<()> {
        let mut first_error = None;
        for channel in channels {
            let path = dir.join(format!("{channel}_enable"));
            let result = match fs::write(&path, "3\n") {
                Err(err) if err.kind() == io::ErrorKind::InvalidInput => fs::write(&path, "2\n"),
                other => other,
            };
            if let Err(err) = result
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Writes all eight points to every `pwm*` channel, then enables the curve.
    /// Any failure disables the curve again so the firmware takes over.
    pub fn set_fan_curve(&self, points: [(u8, u8); 8]) -> io::Result<[(u8, u8); 8]> {
        let safe = enforce_fan_safety(points);
        let dir = self.fan_curve_dir().ok_or_else(Self::missing_fan_dir)?;
        let channels = self.fan_channels_or_error(&dir)?;

        let result = (|| -> io::Result<()> {
            for channel in &channels {
                for (i, (temp, pct)) in safe.iter().enumerate() {
                    let n = i + 1;
                    write_point(&dir.join(format!("{channel}_auto_point{n}_temp")), *temp)?;
                    write_point(
                        &dir.join(format!("{channel}_auto_point{n}_pwm")),
                        fan_pct_to_pwm(*pct),
                    )?;
                }
            }
            for channel in &channels {
                fs::write(dir.join(format!("{channel}_enable")), "1\n")?;
            }
            Ok(())
        })();

        if let Err(err) = result {
            let _ = Self::disable_channels(&dir, &channels);
            return Err(err);
        }
        Ok(safe)
    }

    /// Returns all channels to firmware automatic mode (`pwm*_enable = 3`, fallback `2`).
    pub fn disable_fan_curve(&self) -> io::Result<()> {
        let dir = self.fan_curve_dir().ok_or_else(Self::missing_fan_dir)?;
        let channels = self.fan_channels_or_error(&dir)?;
        Self::disable_channels(&dir, &channels)
    }

    /// Reads the real `pwm*_enable` files: the custom curve counts as enabled
    /// only when every channel reports `1`.
    pub fn fan_curve_enabled(&self) -> io::Result<bool> {
        let dir = self.fan_curve_dir().ok_or_else(Self::missing_fan_dir)?;
        let channels = self.fan_channels_or_error(&dir)?;
        let mut enabled = true;
        for channel in channels {
            let value = read_trimmed(&dir.join(format!("{channel}_enable")));
            if value.as_deref() != Some("1") {
                enabled = false;
            }
        }
        Ok(enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(test: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("deckpanel-fan-{test}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn make_fan_tree(root: &Path) {
        let dir = root.join("class/hwmon/hwmon7");
        write_file(&dir.join("name"), "asus_custom_fan_curve\n");
        for ch in ["pwm1", "pwm2"] {
            write_file(&dir.join(format!("{ch}_enable")), "2\n");
            for n in 1..=8 {
                write_file(&dir.join(format!("{ch}_auto_point{n}_temp")), "40\n");
                write_file(&dir.join(format!("{ch}_auto_point{n}_pwm")), "0\n");
            }
        }
    }

    fn read_enable(root: &Path, ch: &str) -> String {
        fs::read_to_string(root.join(format!("class/hwmon/hwmon7/{ch}_enable")))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn read_pwm(root: &Path, ch: &str, n: usize) -> u8 {
        fs::read_to_string(root.join(format!("class/hwmon/hwmon7/{ch}_auto_point{n}_pwm")))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn read_temp(root: &Path, ch: &str, n: usize) -> u8 {
        fs::read_to_string(root.join(format!("class/hwmon/hwmon7/{ch}_auto_point{n}_temp")))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    #[test]
    fn safety_enforces_floors_temperature_bounds_and_monotonicity() {
        let curve = enforce_fan_safety([
            (10, 0),
            (72, 5),
            (78, 10),
            (82, 10),
            (88, 20),
            (91, 20),
            (96, 1),
            (99, 1),
        ]);
        assert_eq!(curve[0].0, 30);
        assert_eq!(curve[7].0, 95);
        for i in 1..8 {
            assert!(curve[i - 1].0 <= curve[i].0);
            assert!(curve[i - 1].1 <= curve[i].1);
        }
        // The 30 -> 72 °C segment must already reach 30 % at 70 °C.
        assert_eq!(curve[0].1, 30);
        // 72 °C -> 30 %, 82 °C -> 55 %, 90-91 °C -> 80 %, 95 °C -> 100 %.
        assert_eq!(curve[1].1, 30);
        assert_eq!(curve[3].1, 55);
        assert_eq!(curve[4].1, 80);
        assert_eq!(curve[5].1, 80);
        assert_eq!(curve[6].1, 100);

        let low = enforce_fan_safety([(10, 0); 8]);
        assert_eq!(low[0].0, 30);
        assert_eq!(low[7].0, 85);
        // Held from 85 °C through 100 °C, and 95 °C requires 100 %.
        assert_eq!(low[7].1, 100);
        assert!(low.iter().all(|point| point.1 >= FAN_MIN_PCT));
        assert_eq!(low[0].1, FAN_MIN_PCT);
        // Every DeckPanel curve keeps the fan spinning even at the coldest point.
        for points in [
            FanMode::Quiet.points(default_fan_custom_points()).unwrap(),
            FanMode::Cool.points(default_fan_custom_points()).unwrap(),
            FanMode::Custom.points(default_fan_custom_points()).unwrap(),
        ] {
            for temp in 30..=100u8 {
                assert!(fan_curve_pct(points, temp) + 1e-4 >= f32::from(FAN_MIN_PCT));
            }
            for (_, pct) in points {
                assert!(pct >= FAN_MIN_PCT);
            }
        }

        // Every integer temperature from 30 to 100 °C meets the floor.
        for temp in 30..=100u8 {
            let value = fan_curve_pct(curve, temp);
            let floor = fan_safety_floor(temp);
            assert!(
                value + 1e-4 >= f32::from(floor),
                "{temp} °C: {value} < {floor} (curve {curve:?})"
            );
        }
    }

    #[test]
    fn safety_floors_every_temperature_on_an_interpolated_held_curve() {
        // Regression: seven points at 69 °C/0 % and one at 85 °C/55 % used to
        // leave 70-84 °C and 90-100 °C below the hard floor.
        let raw = [
            (69, 0),
            (69, 0),
            (69, 0),
            (69, 0),
            (69, 0),
            (69, 0),
            (69, 0),
            (85, 55),
        ];
        let curve = enforce_fan_safety(raw);
        assert_eq!(curve, enforce_fan_safety(curve));
        for temp in 30..=100u8 {
            let value = fan_curve_pct(curve, temp);
            let floor = fan_safety_floor(temp);
            assert!(
                value + 1e-4 >= f32::from(floor),
                "{temp} °C: {value} < {floor} (curve {curve:?})"
            );
            if temp >= 95 {
                assert!(value >= 99.99, "{temp} °C: {value}");
            }
        }
        assert_eq!(curve[7].1, 100);
    }

    #[test]
    fn safety_floors_are_checked_across_random_curves() {
        for seed in 0u32..200 {
            let mut value = seed.wrapping_mul(2654435761);
            let mut next = || {
                value = value.wrapping_mul(1664525).wrapping_add(1013904223);
                ((value >> 16) % 96) as u8
            };
            let raw = std::array::from_fn(|_| (next(), next()));
            let curve = enforce_fan_safety(raw);
            for temp in 30..=100u8 {
                let floor = f32::from(fan_safety_floor(temp));
                assert!(floor >= f32::from(FAN_MIN_PCT));
                assert!(
                    fan_curve_pct(curve, temp) + 1e-4 >= floor,
                    "seed {seed} temp {temp} curve {curve:?}"
                );
            }
            for i in 1..8 {
                assert!(curve[i - 1].0 <= curve[i].0);
                assert!(curve[i - 1].1 <= curve[i].1);
            }
        }
    }

    #[test]
    fn pct_and_pwm_convert_both_ways() {
        for pct in [0u8, 5, 10, 20, 50, 95, 100] {
            assert_eq!(fan_pwm_to_pct(fan_pct_to_pwm(pct)), pct);
        }
        assert_eq!(fan_pct_to_pwm(100), 255);
        assert_eq!(fan_pct_to_pwm(0), 0);
    }

    #[test]
    fn mode_defaults_are_safe_and_parse() {
        let fan = FanConfig::default();
        assert_eq!(fan.mode, FanMode::Auto);
        assert_eq!(fan.custom, default_fan_custom_points());
        for mode in FanMode::ALL {
            assert_eq!(mode.as_str().parse::<FanMode>().unwrap(), mode);
            if let Some(points) = mode.points(fan.custom) {
                assert_eq!(points, enforce_fan_safety(points));
            }
        }
        assert!(
            "bogus"
                .parse::<FanMode>()
                .unwrap_err()
                .to_string()
                .contains("bogus")
        );
    }

    #[test]
    fn sysfs_writes_all_points_for_both_channels_then_enables() {
        let tmp = TempDir::new("write");
        make_fan_tree(&tmp.path);
        let sysfs = Sysfs::new(&tmp.path);
        assert!(sysfs.has_fan_curve());

        let applied = sysfs
            .set_fan_curve(fan_points_from_pct([5, 10, 20, 30, 45, 60, 80, 100]))
            .unwrap();
        assert_eq!(
            applied,
            fan_points_from_pct([10, 10, 20, 30, 45, 60, 80, 100])
        );
        for temp in 30..=100u8 {
            assert!(fan_curve_pct(applied, temp) + 1e-4 >= f32::from(FAN_MIN_PCT));
        }
        for ch in ["pwm1", "pwm2"] {
            assert_eq!(read_enable(&tmp.path, ch), "1");
            for n in 1..=8 {
                assert_eq!(read_temp(&tmp.path, ch, n), FAN_TEMPS[n - 1]);
                assert_eq!(read_pwm(&tmp.path, ch, n), fan_pct_to_pwm(applied[n - 1].1));
            }
        }
        let read_back = sysfs.fan_points().unwrap();
        assert_eq!(
            read_back.iter().map(|p| p.1).collect::<Vec<_>>(),
            applied.iter().map(|p| p.1).collect::<Vec<_>>()
        );
    }

    #[test]
    fn mid_write_failure_falls_back_to_auto_and_never_enables() {
        let tmp = TempDir::new("fail-point");
        make_fan_tree(&tmp.path);
        // Make one point unwritable (a directory) so the point loop fails.
        let bad = tmp.path.join("class/hwmon/hwmon7/pwm2_auto_point8_pwm");
        fs::remove_file(&bad).unwrap();
        fs::create_dir(&bad).unwrap();

        let sysfs = Sysfs::new(&tmp.path);
        assert!(sysfs.set_fan_curve(default_fan_custom_points()).is_err());
        assert_eq!(read_enable(&tmp.path, "pwm1"), "3");
        assert_eq!(read_enable(&tmp.path, "pwm2"), "3");

        // Failure while enabling the second channel disables the first one again.
        let tmp = TempDir::new("fail-enable");
        make_fan_tree(&tmp.path);
        let enable2 = tmp.path.join("class/hwmon/hwmon7/pwm2_enable");
        fs::remove_file(&enable2).unwrap();
        fs::create_dir(&enable2).unwrap();
        let sysfs = Sysfs::new(&tmp.path);
        assert!(sysfs.set_fan_curve(default_fan_custom_points()).is_err());
        assert_eq!(read_enable(&tmp.path, "pwm1"), "3");
    }

    #[test]
    fn fan_curve_enabled_reads_real_enable_files() {
        let tmp = TempDir::new("enabled");
        make_fan_tree(&tmp.path);
        let sysfs = Sysfs::new(&tmp.path);
        assert!(!sysfs.fan_curve_enabled().unwrap());
        sysfs.set_fan_curve(default_fan_custom_points()).unwrap();
        assert!(sysfs.fan_curve_enabled().unwrap());
        // Firmware or another tool can disable one channel behind our back.
        write_file(&tmp.path.join("class/hwmon/hwmon7/pwm2_enable"), "2\n");
        assert!(!sysfs.fan_curve_enabled().unwrap());
    }

    #[test]
    fn disable_and_missing_hwmon() {
        let tmp = TempDir::new("disable");
        make_fan_tree(&tmp.path);
        let sysfs = Sysfs::new(&tmp.path);
        sysfs.set_fan_curve(default_fan_custom_points()).unwrap();
        sysfs.disable_fan_curve().unwrap();
        assert_eq!(read_enable(&tmp.path, "pwm1"), "3");
        assert_eq!(read_enable(&tmp.path, "pwm2"), "3");

        let empty = TempDir::new("missing");
        let sysfs = Sysfs::new(&empty.path);
        assert!(!sysfs.has_fan_curve());
        assert_eq!(
            sysfs.disable_fan_curve().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            sysfs
                .set_fan_curve(default_fan_custom_points())
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }
}
