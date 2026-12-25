//! Host detection. Callers can supply a different target via Platform::new.

use crate::version::{Arch, OsName, Platform};

impl OsName {
    /// Detected OS of the running process.
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            OsName::Windows
        }
        #[cfg(target_os = "macos")]
        {
            OsName::Osx
        }
        #[cfg(target_os = "linux")]
        {
            OsName::Linux
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            OsName::Unknown
        }
    }
}

impl Arch {
    /// Detected architecture of the running process.
    pub const fn current() -> Self {
        #[cfg(target_arch = "x86")]
        {
            Arch::X86
        }
        #[cfg(target_arch = "x86_64")]
        {
            Arch::X86_64
        }
        #[cfg(target_arch = "aarch64")]
        {
            Arch::Arm64
        }
        #[cfg(target_arch = "arm")]
        {
            Arch::Arm32
        }
        #[cfg(not(any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "arm"
        )))]
        {
            Arch::Unknown
        }
    }
}

impl Platform {
    /// Detect the current platform.
    pub fn current() -> Self {
        Self {
            os: OsName::current(),
            arch: Arch::current(),
            os_version: os_version_string(),
        }
    }
}

#[cfg(target_os = "macos")]
fn os_version_string() -> String {
    let xml = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
        .unwrap_or_default();
    xml.split_once("<key>ProductVersion</key>")
        .and_then(|(_, value)| value.split_once("<string>"))
        .and_then(|(_, value)| value.split_once("</string>"))
        .map(|(version, _)| version.trim().to_owned())
        .unwrap_or_default()
}

#[cfg(windows)]
fn os_version_string() -> String {
    let v = windows_version::OsVersion::current();
    format!("{}.{}.{}", v.major, v.minor, v.build)
}

#[cfg(target_os = "linux")]
fn os_version_string() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_default()
        .trim()
        .to_owned()
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn os_version_string() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::{Features, Placeholders, arguments::evaluate_default_user_jvm};

    fn gc_flags(platform: &Platform) -> (bool, bool) {
        let version =
            crate::version::parse_version(include_bytes!("../tests/fixtures/version.json"))
                .unwrap();
        let flags = evaluate_default_user_jvm(
            version.arguments.as_ref(),
            platform,
            &Features::default(),
            &Placeholders::new(),
        );
        (
            flags.iter().any(|s| s == "-XX:+UseZGC"),
            flags.iter().any(|s| s == "-XX:+UseG1GC"),
        )
    }

    #[test]
    fn windows_bounds_in_26_3_are_inclusive() {
        for (build, expected) in [
            ("10.0.17133", (false, true)),
            ("10.0.17134", (true, true)),
            ("10.0.17135", (true, false)),
            ("10.0.22631", (true, false)),
            ("", (false, false)),
        ] {
            assert_eq!(
                gc_flags(&Platform::new(OsName::Windows, Arch::X86_64, build)),
                expected,
                "{build}"
            );
        }
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn host_supplies_real_platform_facts() {
        let host = Platform::current();
        assert_eq!(host.arch, Arch::parse(std::env::consts::ARCH));
        assert!(!host.os_version.is_empty());
        #[cfg(windows)]
        {
            let build = host
                .os_version
                .split('.')
                .nth(2)
                .unwrap()
                .parse::<u32>()
                .unwrap();
            assert!(build > 0);
            assert_eq!(gc_flags(&host), (build >= 17134, build <= 17134));
        }
    }
}
