//! `drawbar` - system-wide Git shim and maintenance toolkit for concurrent coding agents.

pub mod resolve;

/// Returns the crate version string.
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Determines whether argv[0] indicates invocation in Git shim mode.
#[must_use]
pub fn is_git_shim_invocation(argv0: Option<&str>) -> bool {
    let Some(raw) = argv0 else {
        return false;
    };
    let name = std::path::Path::new(raw).file_name().and_then(|n| n.to_str()).unwrap_or(raw);
    name == "git" || name.eq_ignore_ascii_case("git.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[test]
    fn detects_git_shim_invocation() {
        assert!(is_git_shim_invocation(Some("git")));
        assert!(is_git_shim_invocation(Some("/usr/local/bin/git")));
        assert!(is_git_shim_invocation(Some("git.exe")));
        assert!(!is_git_shim_invocation(Some("drawbar")));
        assert!(!is_git_shim_invocation(Some("/usr/local/bin/drawbar")));
        assert!(!is_git_shim_invocation(None));
    }
}
