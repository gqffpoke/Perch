//! Shared host samples of the child process only, not the test runner.
use std::process::Command;
#[cfg(unix)]
use std::{fs, path::Path};

#[derive(Debug)]
pub(super) struct ResourceSample {
    pub(super) cpu_seconds: f64,
    pub(super) rss_bytes: u64,
    pub(super) peak_bytes: u64,
    pub(super) threads: u64,
    pub(super) handles: u64,
}

#[cfg(windows)]
pub(super) fn resources(pid: u32) -> ResourceSample {
    let code = format!(
        "$p=Get-Process -Id {pid} -ErrorAction Stop; Write-Output @($p.TotalProcessorTime.Ticks,$p.WorkingSet64,$p.PeakWorkingSet64,$p.Threads.Count,$p.HandleCount)"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &code])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let fields: Vec<u64> = text
        .split_whitespace()
        .map(|line| line.parse().unwrap())
        .collect();
    ResourceSample {
        cpu_seconds: fields[0] as f64 / 10_000_000.0,
        rss_bytes: fields[1],
        peak_bytes: fields[2],
        threads: fields[3],
        handles: fields[4],
    }
}

#[cfg(unix)]
pub(super) fn resources(pid: u32) -> ResourceSample {
    let root = Path::new("/proc").join(pid.to_string());
    let stat = fs::read_to_string(root.join("stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let clock = Command::new("getconf").arg("CLK_TCK").output().unwrap();
    let divisor: f64 = String::from_utf8(clock.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let cpu = fields[11].parse::<f64>().unwrap() + fields[12].parse::<f64>().unwrap();
    let status = fs::read_to_string(root.join("status")).unwrap();
    let value = |key| {
        status
            .lines()
            .find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|n| n.parse::<u64>().ok())
            })
            .unwrap()
    };
    ResourceSample {
        cpu_seconds: cpu / divisor,
        rss_bytes: value("VmRSS:") * 1024,
        peak_bytes: value("VmHWM:") * 1024,
        threads: value("Threads:"),
        handles: fs::read_dir(root.join("fd")).unwrap().count() as u64,
    }
}
