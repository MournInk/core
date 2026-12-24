//! Maven coordinate parsing and artifact path construction.
//!
//! Minecraft libraries are identified by Maven coordinates
//! `group:artifact:version[:classifier][@extension]`. Metadata from official
//! sources normally also carries the exact `path`, `sha1` and `url`, but mod
//! loaders (Fabric/Quilt) only publish coordinates + a Maven base URL, and some
//! Forge libraries in old install profiles are coordinate-only. This module
//! derives everything from the coordinate when needed.

/// A parsed Maven coordinate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coordinate {
    /// `group` segment (dots allowed).
    pub group: String,
    /// `artifact` segment.
    pub artifact: String,
    /// `version` segment.
    pub version: String,
    /// Optional classifier (`natives-linux`, `sources`, …).
    pub classifier: Option<String>,
    /// File extension, defaults to `jar`.
    pub extension: String,
}

impl Coordinate {
    /// Parse `group:artifact:version[:classifier][@ext]`.
    ///
    /// Returns `None` for malformed input (fewer than three segments, empty
    /// parts). Unknown trailing parts are tolerated by joining them into the
    /// classifier, mirroring the official launcher's lenient behavior.
    pub fn parse(name: &str) -> Option<Coordinate> {
        let (coords, ext) = match name.split_once('@') {
            Some((c, e)) if !e.is_empty() => (c, e.to_string()),
            _ => (name, "jar".to_string()),
        };
        let mut parts = coords.split(':');
        let group = parts.next()?;
        let artifact = parts.next()?;
        let version = parts.next()?;
        if group.is_empty() || artifact.is_empty() || version.is_empty() {
            return None;
        }
        let rest: Vec<&str> = parts.collect();
        let classifier = if rest.is_empty() {
            None
        } else {
            let joined = rest.join(":");
            // `g:a:v:` and `g:a:v::x` are malformed Maven, not "no classifier".
            if joined.is_empty() || joined.starts_with(':') {
                return None;
            }
            Some(joined)
        };
        Some(Coordinate {
            group: group.to_string(),
            artifact: artifact.to_string(),
            version: version.to_string(),
            classifier,
            extension: ext,
        })
    }

    /// The artifact path relative to a Maven repository root.
    ///
    /// `group/with/slashes/artifact/version/artifact-version[-classifier].ext`
    pub fn path(&self) -> String {
        let mut path =
            String::with_capacity(self.group.len() + self.artifact.len() + self.version.len() + 24);
        for part in self.group.split('.') {
            path.push_str(part);
            path.push('/');
        }
        path.push_str(&self.artifact);
        path.push('/');
        path.push_str(&self.version);
        path.push('/');
        path.push_str(&self.artifact);
        path.push('-');
        path.push_str(&self.version);
        if let Some(c) = &self.classifier {
            path.push('-');
            path.push_str(c);
        }
        path.push('.');
        path.push_str(&self.extension);
        path
    }

    /// The deduplication key: `group:artifact[:classifier]`.
    ///
    /// Version is intentionally excluded: two versions of the same artifact must
    /// not both appear on the classpath, and the child (later) wins.
    pub fn dedupe_key(&self) -> String {
        match &self.classifier {
            Some(c) => format!("{}:{}:{}", self.group, self.artifact, c),
            None => format!("{}:{}", self.group, self.artifact),
        }
    }

    /// Classifier for a legacy natives entry.
    ///
    /// Some versions use `${arch}` inside the native classifier; substitute the
    /// platform bitness (32/64), which is what the official launcher does.
    pub fn classifier_with_arch(template: &str, arch_bits: u8) -> String {
        template.replace("${arch}", &arch_bits.to_string())
    }
}

/// Join a Maven base URL and an artifact path.
pub fn join_maven_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let mut out = String::with_capacity(base.len() + 1 + path.len());
    out.push_str(base);
    out.push('/');
    out.push_str(path);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_variants() {
        let c = Coordinate::parse("org.lwjgl:lwjgl:3.3.3").unwrap();
        assert_eq!(c.group, "org.lwjgl");
        assert_eq!(c.extension, "jar");
        assert_eq!(c.path(), "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar");
        assert_eq!(c.dedupe_key(), "org.lwjgl:lwjgl");

        let c = Coordinate::parse("org.lwjgl:lwjgl:3.3.3:natives-macos-arm64").unwrap();
        assert_eq!(
            c.path(),
            "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.jar"
        );
        assert_eq!(c.dedupe_key(), "org.lwjgl:lwjgl:natives-macos-arm64");

        let c = Coordinate::parse("net.minecraftforge:installer:2.1.1:shrunk@jar").unwrap();
        assert_eq!(c.classifier.as_deref(), Some("shrunk"));
        assert_eq!(c.extension, "jar");
    }

    #[test]
    fn parse_invalid() {
        assert!(Coordinate::parse("").is_none());
        assert!(Coordinate::parse("a:b").is_none());
        assert!(Coordinate::parse("a::1").is_none());
        assert!(Coordinate::parse("g:a:1:").is_none());
        assert!(Coordinate::parse("g:a:1::x").is_none());
    }

    #[test]
    fn arch_classifier() {
        assert_eq!(
            Coordinate::classifier_with_arch("natives-windows-${arch}", 64),
            "natives-windows-64"
        );
        assert_eq!(
            Coordinate::classifier_with_arch("natives-macos", 64),
            "natives-macos"
        );
    }

    #[test]
    fn maven_url_join() {
        assert_eq!(
            join_maven_url("https://maven.fabricmc.net/", "a/b/c.jar"),
            "https://maven.fabricmc.net/a/b/c.jar"
        );
    }
}
