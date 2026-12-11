//! Well-known per-user locations, resolved the same way on every platform.

use std::ffi::OsString;
use std::path::PathBuf;

/// The user's home directory: `HOME`, else `USERPROFILE`. Windows does not
/// set `HOME` for desktop-launched apps, so relying on it alone breaks every
/// turn there. Empty values count as unset.
pub fn home_dir() -> Option<PathBuf> {
    home_from(|key| std::env::var_os(key))
}

fn home_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(lookup)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(vars: &[(&str, &str)]) -> Option<PathBuf> {
        home_from(|key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn home_wins_over_userprofile() {
        let home = resolve(&[("HOME", "/home/a"), ("USERPROFILE", "/users/b")]);
        assert_eq!(home, Some(PathBuf::from("/home/a")));
    }

    #[test]
    fn userprofile_is_used_when_home_is_missing_or_empty() {
        let expected = Some(PathBuf::from(r"C:\Users\a"));
        assert_eq!(resolve(&[("USERPROFILE", r"C:\Users\a")]), expected);
        assert_eq!(
            resolve(&[("HOME", ""), ("USERPROFILE", r"C:\Users\a")]),
            expected
        );
    }

    #[test]
    fn neither_variable_resolves_to_none() {
        assert_eq!(resolve(&[]), None);
    }
}
