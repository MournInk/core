//! Download mirrors (BMCLAPI, custom reverse proxies) with URL rewriting.
//!
//! Mojang's CDNs are fast for most users but unreachable or slow in some
//! networks. The de-facto mirror used by the Chinese launcher ecosystem is
//! BMCLAPI (`https://bmclapi2.bangbang93.com`), which mirrors launcher metadata,
//! libraries, assets and Forge Maven. MCL models a mirror as an ordered list of
//! rewrite rules: the downloader asks for candidate URLs and tries them in order,
//! so a failing mirror degrades to the official source (or vice versa) instead of
//! failing the install.

/// The BMCLAPI base URL.
pub const BMCLAPI: &str = "https://bmclapi2.bangbang93.com";

/// HTTP headers used for the `x-bmclapi-hash` trust header.
pub const BMCLAPI_HASH_HEADER: &str = "x-bmclapi-hash";

/// Which mirror set to prefer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MirrorPreference {
    /// Official Mojang/Forge/Fabric hosts first, mirrors as fallback.
    #[default]
    OfficialFirst,
    /// Mirror first, official as fallback.
    MirrorFirst,
    /// Only official hosts.
    OfficialOnly,
}

/// Mirrors to use for a launcher instance.
#[derive(Debug, Clone)]
pub struct Mirrors {
    /// Preference order.
    pub preference: MirrorPreference,
    /// Use BMCLAPI for Mojang/Forge hosts.
    pub bmclapi: bool,
    /// Additional custom base URL that replaces Mojang hosts (e.g. MCIM or a
    /// company-internal cache). Applied with the same host mapping as BMCLAPI.
    pub custom_base: Option<String>,
}

impl Default for Mirrors {
    fn default() -> Self {
        Self {
            preference: MirrorPreference::OfficialFirst,
            bmclapi: true,
            custom_base: None,
        }
    }
}

impl Mirrors {
    /// Official hosts only.
    pub fn official() -> Self {
        Self {
            preference: MirrorPreference::OfficialOnly,
            bmclapi: false,
            custom_base: None,
        }
    }

    /// BMCLAPI first.
    pub fn bmclapi_first() -> Self {
        Self {
            preference: MirrorPreference::MirrorFirst,
            bmclapi: true,
            custom_base: None,
        }
    }

    /// Rewrite a URL for a mirror base, returning `None` when the host is not
    /// mirrored.
    fn rewrite_for(base: &str, url: &str) -> Option<String> {
        let base = base.trim_end_matches('/');
        // Mojang metadata CDNs: same path on the mirror.
        for host in [
            "https://launchermeta.mojang.com",
            "https://piston-meta.mojang.com",
            "https://piston-data.mojang.com",
            "https://launcher.mojang.com",
            "https://resources.download.minecraft.net",
            "https://libraries.minecraft.net",
            "https://files.minecraftforge.net/maven",
            "https://maven.minecraftforge.net",
            "https://maven.neoforged.net/releases",
        ] {
            if let Some(rest) = url.strip_prefix(host) {
                let mapped = match host {
                    "https://libraries.minecraft.net" => format!("{base}/maven{rest}"),
                    "https://resources.download.minecraft.net" => {
                        format!("{base}/assets{rest}")
                    }
                    "https://files.minecraftforge.net/maven" => {
                        format!("{base}/maven{rest}")
                    }
                    "https://maven.minecraftforge.net" => format!("{base}/maven{rest}"),
                    "https://maven.neoforged.net/releases" => {
                        format!("{base}/maven{rest}")
                    }
                    _ => format!("{base}{rest}"),
                };
                return Some(mapped);
            }
        }
        None
    }

    /// Candidate URLs for `url`, best first. Always ends with `url` itself unless
    /// [`MirrorPreference::OfficialOnly`] is used and the URL is not official.
    pub fn candidates(&self, url: &str, size_hint: Option<u64>) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(3);
        let mut push = |u: String| {
            if !out.contains(&u) {
                out.push(u);
            }
        };
        let mut mirror_urls = Vec::new();
        if self.bmclapi {
            if let Some(m) = Self::rewrite_for(BMCLAPI, url) {
                mirror_urls.push(m);
            }
        }
        if let Some(custom) = &self.custom_base {
            if let Some(m) = Self::rewrite_for(custom, url) {
                mirror_urls.push(m);
            }
        }
        match self.preference {
            MirrorPreference::MirrorFirst => {
                for m in &mirror_urls {
                    push(m.clone());
                }
                push(url.to_string());
            }
            MirrorPreference::OfficialFirst => {
                push(url.to_string());
                for m in &mirror_urls {
                    push(m.clone());
                }
            }
            MirrorPreference::OfficialOnly => {
                push(url.to_string());
            }
        }
        let _ = size_hint;
        out
    }

    /// True when at least one mirror is configured.
    pub fn has_mirrors(&self) -> bool {
        self.bmclapi || self.custom_base.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_libraries_and_assets() {
        let m = Mirrors::bmclapi_first();
        let urls = m.candidates(
            "https://libraries.minecraft.net/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
            None,
        );
        assert_eq!(
            urls[0],
            "https://bmclapi2.bangbang93.com/maven/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar"
        );
        assert!(urls[1].starts_with("https://libraries.minecraft.net/"));
        let urls = m.candidates("https://resources.download.minecraft.net/ab/abcdef", None);
        assert_eq!(urls[0], "https://bmclapi2.bangbang93.com/assets/ab/abcdef");
    }

    #[test]
    fn official_first_keeps_original_first() {
        let m = Mirrors::default();
        let urls = m.candidates("https://piston-meta.mojang.com/a/b.json", None);
        assert_eq!(urls[0], "https://piston-meta.mojang.com/a/b.json");
        assert_eq!(urls[1], "https://bmclapi2.bangbang93.com/a/b.json");
    }

    #[test]
    fn non_mirrored_urls_unchanged() {
        let m = Mirrors::bmclapi_first();
        let urls = m.candidates("https://meta.fabricmc.net/v2/versions/loader", None);
        assert_eq!(urls, vec!["https://meta.fabricmc.net/v2/versions/loader"]);
    }

    #[test]
    fn custom_base() {
        let m = Mirrors {
            preference: MirrorPreference::MirrorFirst,
            bmclapi: false,
            custom_base: Some("https://cache.example.com".into()),
        };
        let urls = m.candidates("https://piston-data.mojang.com/v1/objects/aa", None);
        assert_eq!(urls[0], "https://cache.example.com/v1/objects/aa");
        assert_eq!(urls[1], "https://piston-data.mojang.com/v1/objects/aa");
    }
}
