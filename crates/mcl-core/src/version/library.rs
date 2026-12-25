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
    /// Reject ambiguous separators and unsafe path components.
    pub fn parse(name: &str) -> Option<Coordinate> {
        fn valid(value: &str) -> bool {
            !value.contains(['@', '#', '%'])
                && !value.contains(char::is_whitespace)
                && crate::domain::validate_path_component(value, "coordinate").is_ok()
        }
        let (coords, extension) = name.split_once('@').unwrap_or((name, "jar"));
        let mut parts = coords.split(':');
        let group = parts.next()?;
        let artifact = parts.next()?;
        let version = parts.next()?;
        let classifier = parts.next();
        if parts.next().is_some()
            || !group.split('.').all(valid)
            || ![artifact, version, extension].into_iter().all(valid)
            || classifier.is_some_and(|c| !valid(c))
        {
            return None;
        }
        Some(Coordinate {
            group: group.to_owned(),
            artifact: artifact.to_owned(),
            version: version.to_owned(),
            classifier: classifier.map(str::to_owned),
            extension: extension.to_owned(),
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

/// Resolve an artifact reference relative to a repository directory.
/// An explicit absolute URL takes precedence over any repository override.
pub(crate) fn artifact_url(base: &str, reference: &str) -> crate::Result<String> {
    use url::{ParseError, Url};
    let invalid = || crate::Error::InvalidVersion("invalid Maven artifact URL".into());
    if reference.starts_with("//") || reference.contains('\\') {
        return Err(invalid());
    }
    let resolved = match Url::parse(reference) {
        Ok(url) => url,
        Err(ParseError::RelativeUrlWithoutBase) => {
            let directory = join_maven_url(base, "");
            let base = Url::parse(&directory).map_err(|_| invalid())?;
            base.join(reference).map_err(|_| invalid())?
        }
        Err(_) => return Err(invalid()),
    };
    if !matches!(resolved.scheme(), "https" | "http") || resolved.host_str().is_none() {
        return Err(invalid());
    }
    Ok(resolved.into())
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
    fn reject_nonportable_or_ambiguous_coordinates() {
        for coord in [
            "a:b:1@",
            "a:b:1@x@y",
            "a:b:1:c:d",
            "a:b:1:c:",
            "a..b:c:1",
            "a:b:..",
            "a:b:1@../jar",
            "a:b:1:a/b",
            "a:b:1:a%2fb",
            "a:b:1@x:y",
        ] {
            assert!(Coordinate::parse(coord).is_none(), "{coord}");
        }
        assert_eq!(
            Coordinate::parse("a.b:c:1.2+build.4:universal@jar")
                .unwrap()
                .path(),
            "a/b/c/1.2+build.4/c-1.2+build.4-universal.jar"
        );
    }

    #[test]
    fn repository_directory_resolves_relative_artifact_urls() {
        for base in ["https://repo.invalid/maven/", "https://repo.invalid/maven"] {
            for (reference, expected) in [
                ("lib/a.jar", "https://repo.invalid/maven/lib/a.jar"),
                ("/root/a.jar", "https://repo.invalid/root/a.jar"),
                (
                    "https://cdn.invalid/a.jar?rev=2",
                    "https://cdn.invalid/a.jar?rev=2",
                ),
            ] {
                assert_eq!(artifact_url(base, reference).unwrap(), expected);
            }
            for reference in ["file:///tmp/x", "//other.invalid/x", r"x\y"] {
                assert!(artifact_url(base, reference).is_err());
            }
        }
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
