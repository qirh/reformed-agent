//! Shared runtime version labeling.

/// Workspace package version embedded at compile time.
pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Only return GitHub release tag pages for the expected owner and repository.
pub fn github_release_page(value: &str, repository: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    let path = url.as_str().strip_prefix("https://github.com/")?;
    let (repo, tag) = path.split_once("/releases/tag/")?;
    let (owner, name) = repo.split_once('/')?;
    if repo != repository
        || owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || url.query().is_some()
        || url.fragment().is_some()
        || tag.is_empty()
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        return None;
    }
    Some(url.into())
}

/// Optional git SHA captured by the build script or release environment.
pub const BUILD_GIT_SHA: Option<&str> = option_env!("HERMES_BUILD_GIT_SHA");

/// Return the optional build git SHA after trimming empty values.
pub fn build_git_sha() -> Option<&'static str> {
    BUILD_GIT_SHA.map(str::trim).filter(|sha| !sha.is_empty())
}

/// Human-readable version line for chat and CLI slash surfaces.
pub fn version_label() -> String {
    format_version_label(build_git_sha())
}

fn format_version_label(sha: Option<&str>) -> String {
    match sha {
        Some(sha) => format!("Reformed Agent v{PACKAGE_VERSION} ({sha})"),
        None => format!("Reformed Agent v{PACKAGE_VERSION}"),
    }
}

/// `v?MAJOR.MINOR.PATCH` with digits only and no leading zeros, so a tag is also a safe
/// URL path segment.
pub fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut next = || {
        parts
            .next()
            .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
            .filter(|part| *part == "0" || !part.starts_with('0'))?
            .parse::<u64>()
            .ok()
    };
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_link_requires_one_repository_and_one_tag() {
        for path in [
            "org",
            "/name",
            "org/",
            "org/name/extra",
            "org/name?q",
            "org/name#section",
        ] {
            let page = format!("https://github.com/{path}/releases/tag/v1");
            assert_eq!(github_release_page(&page, path), None);
        }
        let page = "https://github.com/org/name/releases/tag/v1.2.3-beta+1";
        assert_eq!(github_release_page(page, "org/name").as_deref(), Some(page));
        assert_eq!(github_release_page(page, "org/other"), None);
    }

    #[test]
    fn version_label_contains_product_and_version() {
        let label = version_label();
        assert!(label.starts_with("Reformed Agent v"));
        assert!(label.contains(PACKAGE_VERSION));
    }

    #[test]
    fn build_git_sha_is_empty_or_trimmed() {
        assert!(build_git_sha().is_none_or(|sha| !sha.is_empty() && sha == sha.trim()));
    }

    #[test]
    fn version_label_formats_both_build_metadata_cases() {
        let version = format!("Reformed Agent v{PACKAGE_VERSION}");
        assert_eq!(format_version_label(None), version);
        assert_eq!(
            format_version_label(Some("abc123def456")),
            format!("{version} (abc123def456)")
        );
    }
}
