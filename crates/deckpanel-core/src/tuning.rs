//! CPU boost and GPU clock lock (`amdgpu`).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::Sysfs;

const CPU_BOOST: &str = "devices/system/cpu/cpufreq/boost";
const INTEL_NO_TURBO: &str = "devices/system/cpu/intel_pstate/no_turbo";
const GPU_LEVEL: &str = "power_dpm_force_performance_level";
const GPU_OD: &str = "pp_od_clk_voltage";

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn parse_mhz(token: &str) -> Option<u32> {
    let lower = token.trim().to_ascii_lowercase();
    lower.strip_suffix("mhz")?.parse::<u32>().ok()
}

fn mhz_values(text: &str) -> Vec<u32> {
    text.split(|c: char| c.is_whitespace() || c == ',' || c == ':')
        .filter_map(parse_mhz)
        .collect()
}

fn parse_sclk_range(fragment: &str) -> Option<(u32, u32)> {
    let lower = fragment.to_ascii_lowercase();
    let index = lower.find("sclk")?;
    let rest = fragment[index + 4..].trim_start().trim_start_matches(':');
    let values = mhz_values(rest);
    let (&min, &max) = (values.first()?, values.get(1)?);
    (min > 0 && min <= max).then_some((min, max))
}

/// Parses the SCLK range from `OD_RANGE` in `pp_od_clk_voltage`.
pub fn parse_od_range(text: &str) -> Option<(u32, u32)> {
    let mut in_range = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("OD_RANGE") {
            let rest = rest.trim_start_matches(':').trim();
            in_range = true;
            if !rest.is_empty()
                && let Some(range) = parse_sclk_range(rest)
            {
                return Some(range);
            }
            continue;
        }
        if line.starts_with("OD_SCLK") {
            in_range = false;
            continue;
        }
        if line.starts_with("OD_") {
            in_range = false;
            continue;
        }
        if in_range
            && line.to_ascii_lowercase().starts_with("sclk")
            && let Some(range) = parse_sclk_range(line)
        {
            return Some(range);
        }
    }
    None
}

/// Highest (level 1) SCLK value reported by `OD_SCLK`.
pub fn parse_od_sclk_mhz(text: &str) -> Option<u32> {
    let mut in_sclk = false;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("OD_SCLK") {
            let rest = rest.trim_start_matches(':').trim();
            in_sclk = true;
            if !rest.is_empty() {
                found = mhz_values(rest).last().copied().or(found);
            }
            continue;
        }
        if line.starts_with("OD_") {
            in_sclk = false;
            continue;
        }
        if in_sclk {
            found = mhz_values(line).last().copied().or(found);
        }
    }
    found
}

fn card_index(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("card")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn missing_gpu() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "amdgpu clock control not found")
}

fn write_steps<F>(level: &Path, od: &Path, mhz: u32, write: &mut F) -> io::Result<()>
where
    F: FnMut(&Path, &str) -> io::Result<()>,
{
    let steps = [
        (level, "manual\n".to_owned()),
        (od, format!("s 0 {mhz}\n")),
        (od, format!("s 1 {mhz}\n")),
        (od, "c\n".to_owned()),
    ];
    for (path, value) in steps {
        if let Err(err) = write(path, &value) {
            let _ = write(od, "r\n");
            let _ = write(od, "c\n");
            let _ = write(level, "auto\n");
            return Err(err);
        }
    }
    Ok(())
}

fn unlock_steps<F>(level: &Path, od: &Path, manual: bool, write: &mut F) -> io::Result<()>
where
    F: FnMut(&Path, &str) -> io::Result<()>,
{
    // amdgpu rejects the OD reset commands while already in "auto" (EINVAL),
    // so only write r/c when the level is actually "manual"; always write auto.
    let mut steps: Vec<(&Path, &str)> = Vec::new();
    if manual {
        steps.push((od, "r\n"));
        steps.push((od, "c\n"));
    }
    steps.push((level, "auto\n"));
    let mut result = Ok(());
    for (path, value) in steps {
        if let Err(err) = write(path, value)
            && result.is_ok()
        {
            result = Err(err);
        }
    }
    result
}

impl Sysfs {
    fn cpu_boost_path(&self) -> Option<(PathBuf, bool)> {
        let boost = self.root.join(CPU_BOOST);
        if boost.exists() {
            return Some((boost, false));
        }
        let no_turbo = self.root.join(INTEL_NO_TURBO);
        if no_turbo.exists() {
            return Some((no_turbo, true));
        }
        None
    }

    pub fn cpu_boost_supported(&self) -> bool {
        self.cpu_boost_path().is_some()
    }

    /// `true` when CPU boost is enabled, also through Intel's inverted `no_turbo`.
    pub fn cpu_boost(&self) -> io::Result<bool> {
        let (path, inverted) = self.cpu_boost_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "CPU boost control not found")
        })?;
        let text = fs::read_to_string(&path)?;
        let raw = match text.trim() {
            "0" => false,
            "1" => true,
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid CPU boost value in {}: {other}", path.display()),
                ));
            }
        };
        Ok(if inverted { !raw } else { raw })
    }

    pub fn set_cpu_boost(&self, enabled: bool) -> io::Result<()> {
        let (path, inverted) = self.cpu_boost_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "CPU boost control not found")
        })?;
        let raw = if inverted { !enabled } else { enabled };
        fs::write(&path, if raw { "1\n" } else { "0\n" })
    }

    fn gpu_paths(&self) -> io::Result<(PathBuf, PathBuf)> {
        let entries = fs::read_dir(self.root.join("class/drm"))?;
        let mut cards: Vec<(u32, PathBuf)> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Some((card_index(&name)?, entry.path().join("device")))
            })
            .filter(|(_, device)| device.join(GPU_LEVEL).exists() && device.join(GPU_OD).exists())
            .collect();
        cards.sort_by_key(|(index, _)| *index);
        let (_, device) = cards.into_iter().next().ok_or_else(missing_gpu)?;
        Ok((device.join(GPU_LEVEL), device.join(GPU_OD)))
    }

    pub fn gpu_supported(&self) -> bool {
        self.gpu_paths().is_ok()
    }

    /// Reads `OD_RANGE` SCLK `[min, max]` live from the GPU's `pp_od_clk_voltage`.
    pub fn gpu_clock_range(&self) -> io::Result<(u32, u32)> {
        let (_, od) = self.gpu_paths()?;
        let text = fs::read_to_string(&od)?;
        parse_od_range(&text).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("OD_RANGE SCLK not found in {}", od.display()),
            )
        })
    }

    pub fn gpu_manual(&self) -> io::Result<bool> {
        let (level, _) = self.gpu_paths()?;
        Ok(read_trimmed(&level).as_deref() == Some("manual"))
    }

    pub fn gpu_clock_mhz(&self) -> io::Result<u32> {
        let (_, od) = self.gpu_paths()?;
        let text = fs::read_to_string(&od)?;
        parse_od_sclk_mhz(&text).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("OD_SCLK not found in {}", od.display()),
            )
        })
    }

    /// Returns the GPU to `auto`: `r` -> `c` only when the level is `manual`,
    /// then `auto`.
    pub fn gpu_set_auto(&self) -> io::Result<()> {
        let (level, od) = self.gpu_paths()?;
        let manual = read_trimmed(&level).as_deref() == Some("manual");
        unlock_steps(&level, &od, manual, &mut |path, value| {
            fs::write(path, value)
        })
    }

    /// `0` unlocks (auto); `> 0` clamps live into `OD_RANGE` and locks both
    /// SCLK levels as `manual` -> `s 0` -> `s 1` -> `c`.
    pub fn set_gpu_clock(&self, mhz: u32) -> io::Result<u32> {
        let (level, od) = self.gpu_paths()?;
        if mhz == 0 {
            let manual = read_trimmed(&level).as_deref() == Some("manual");
            unlock_steps(&level, &od, manual, &mut |path, value| {
                fs::write(path, value)
            })?;
            return Ok(0);
        }
        let text = fs::read_to_string(&od)?;
        let (min, max) = parse_od_range(&text).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("OD_RANGE SCLK not found in {}", od.display()),
            )
        })?;
        let clamped = mhz.clamp(min, max);
        write_steps(&level, &od, clamped, &mut |path, value| {
            fs::write(path, value)
        })?;
        Ok(clamped)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(test: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "deckpanel-tuning-{test}-{}-{id}",
                std::process::id()
            ));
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

    const REAL_OD: &str =
        "OD_SCLK:\n0:        800Mhz\n1:       2700Mhz\nOD_RANGE:\nSCLK:     800Mhz       2700Mhz\n";

    fn make_gpu(root: &Path) {
        // card0 exists without the files; card1 is the real amdgpu device.
        write_file(&root.join("class/drm/card0/device/vendor"), "0x1002\n");
        let dev = root.join("class/drm/card1/device");
        write_file(&dev.join(GPU_LEVEL), "auto\n");
        write_file(&dev.join(GPU_OD), REAL_OD);
    }

    fn make_cpu(root: &Path, file: &str, value: &str) {
        write_file(&root.join(file), value);
    }

    #[test]
    fn parses_real_od_range_and_sclk_output() {
        assert_eq!(parse_od_range(REAL_OD), Some((800, 2700)));
        assert_eq!(parse_od_sclk_mhz(REAL_OD), Some(2700));
        let inline = "OD_SCLK: 0: 800Mhz, 1: 2700Mhz\nOD_RANGE: SCLK: 800Mhz 2700Mhz\n";
        assert_eq!(parse_od_range(inline), Some((800, 2700)));
        assert_eq!(parse_od_sclk_mhz(inline), Some(2700));
        assert_eq!(parse_od_range("OD_RANGE:\nSCLK: 900Mhz 500Mhz\n"), None);
        assert_eq!(parse_od_range("bogus"), None);
    }

    #[test]
    fn cpu_boost_uses_boost_then_intel_no_turbo_fallback() {
        let tmp = TempDir::new("cpu");
        let sysfs = Sysfs::new(&tmp.path);
        assert!(!sysfs.cpu_boost_supported());
        assert_eq!(
            sysfs.cpu_boost().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        make_cpu(&tmp.path, CPU_BOOST, "1\n");
        assert!(sysfs.cpu_boost_supported());
        assert!(sysfs.cpu_boost().unwrap());
        sysfs.set_cpu_boost(false).unwrap();
        assert!(!sysfs.cpu_boost().unwrap());
        assert_eq!(fs::read_to_string(tmp.path.join(CPU_BOOST)).unwrap(), "0\n");

        fs::remove_file(tmp.path.join(CPU_BOOST)).unwrap();
        make_cpu(&tmp.path, INTEL_NO_TURBO, "1\n");
        assert!(sysfs.cpu_boost_supported());
        assert!(!sysfs.cpu_boost().unwrap());
        sysfs.set_cpu_boost(true).unwrap();
        assert_eq!(
            fs::read_to_string(tmp.path.join(INTEL_NO_TURBO)).unwrap(),
            "0\n"
        );
        assert!(sysfs.cpu_boost().unwrap());
    }

    #[test]
    fn finds_card1_and_reads_range_and_manual_state() {
        let tmp = TempDir::new("card1");
        make_gpu(&tmp.path);
        let sysfs = Sysfs::new(&tmp.path);
        assert!(sysfs.gpu_supported());
        assert_eq!(sysfs.gpu_clock_range().unwrap(), (800, 2700));
        assert_eq!(sysfs.gpu_clock_mhz().unwrap(), 2700);
        assert!(!sysfs.gpu_manual().unwrap());
    }

    #[test]
    fn gpu_lock_writes_manual_s0_s1_c_in_order_and_clamps() {
        let level = Path::new("/gpu/level");
        let od = Path::new("/gpu/od");
        let mut log = Vec::new();
        write_steps(level, od, 1500, &mut |path, value| {
            log.push((path.to_path_buf(), value.to_owned()));
            Ok(())
        })
        .unwrap();
        let commands: Vec<String> = log.iter().map(|(_, v)| v.clone()).collect();
        assert_eq!(commands, ["manual\n", "s 0 1500\n", "s 1 1500\n", "c\n"]);
        assert!(log.iter().all(|(p, _)| p == level || p == od));

        let tmp = TempDir::new("clamp");
        make_gpu(&tmp.path);
        let sysfs = Sysfs::new(&tmp.path);
        // Way above max clamps to 2700; way below min clamps to 800.
        let level_file = tmp.path.join("class/drm/card1/device").join(GPU_LEVEL);
        // The fake file is overwritten by writes; restore OD_RANGE between calls.
        let od_file = tmp.path.join("class/drm/card1/device").join(GPU_OD);
        assert_eq!(sysfs.set_gpu_clock(99_000).unwrap(), 2700);
        assert_eq!(fs::read_to_string(&level_file).unwrap(), "manual\n");
        assert_eq!(fs::read_to_string(&od_file).unwrap(), "c\n");
        write_file(&od_file, REAL_OD);
        assert_eq!(sysfs.set_gpu_clock(1).unwrap(), 800);
        assert_eq!(fs::read_to_string(&level_file).unwrap(), "manual\n");
    }

    #[test]
    fn gpu_write_failure_rolls_back_r_c_auto() {
        let level = Path::new("/gpu/level");
        let od = Path::new("/gpu/od");
        let mut log = Vec::new();
        let mut calls = 0;
        let result = write_steps(level, od, 1500, &mut |path, value| {
            calls += 1;
            log.push((path.to_path_buf(), value.to_owned()));
            if calls == 2 {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only"))
            } else {
                Ok(())
            }
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let commands: Vec<(PathBuf, String)> = log;
        assert_eq!(
            commands.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(),
            ["manual\n", "s 0 1500\n", "r\n", "c\n", "auto\n"]
        );
        assert_eq!(commands[0].0, level);
        assert_eq!(commands[4].0, level);
    }

    #[test]
    fn gpu_unlock_only_resets_od_when_manual_then_writes_auto() {
        let level = Path::new("/gpu/level");
        let od = Path::new("/gpu/od");
        let mut log = Vec::new();
        unlock_steps(level, od, true, &mut |path, value| {
            log.push((path.to_path_buf(), value.to_owned()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            log.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(),
            ["r\n", "c\n", "auto\n"]
        );

        // Already "auto": writing r/c makes real amdgpu return EINVAL.
        let mut log = Vec::new();
        unlock_steps(level, od, false, &mut |path, value| {
            log.push((path.to_path_buf(), value.to_owned()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            log.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(),
            ["auto\n"]
        );
    }

    #[test]
    fn gpu_auto_from_auto_does_not_touch_od_and_clears_lock() {
        let tmp = TempDir::new("auto-no-einval");
        make_gpu(&tmp.path);
        let sysfs = Sysfs::new(&tmp.path);
        let dev = tmp.path.join("class/drm/card1/device");
        let od = dev.join(GPU_OD);
        // If the implementation wrote r/c here, record it by making the files
        // overwritten; verify they remain untouched in auto mode.
        sysfs.gpu_set_auto().unwrap();
        assert_eq!(fs::read_to_string(dev.join(GPU_LEVEL)).unwrap(), "auto\n");
        assert_eq!(fs::read_to_string(&od).unwrap(), REAL_OD);

        // Manual unlock still clears OD and returns to auto.
        write_file(&dev.join(GPU_LEVEL), "manual\n");
        sysfs.set_gpu_clock(1500).unwrap();
        assert_eq!(fs::read_to_string(dev.join(GPU_LEVEL)).unwrap(), "manual\n");
        assert_eq!(sysfs.set_gpu_clock(0).unwrap(), 0);
        assert_eq!(fs::read_to_string(dev.join(GPU_LEVEL)).unwrap(), "auto\n");
        assert_eq!(fs::read_to_string(&od).unwrap(), "c\n");
    }

    #[test]
    fn public_rollback_on_read_only_pp_od_returns_gpu_to_auto() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new("readonly");
        make_gpu(&tmp.path);
        let dev = tmp.path.join("class/drm/card1/device");
        let od = dev.join(GPU_OD);
        let mut perms = fs::metadata(&od).unwrap().permissions();
        perms.set_mode(0o444);
        fs::set_permissions(&od, perms).unwrap();

        let sysfs = Sysfs::new(&tmp.path);
        let err = sysfs.set_gpu_clock(1500).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(dev.join(GPU_LEVEL)).unwrap(), "auto\n");
    }
}
