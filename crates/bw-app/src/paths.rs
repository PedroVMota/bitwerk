//! Where bitwerk keeps its own files: one folder in the user's data folder.
//!
//! | System | Folder |
//! |---|---|
//! | macOS | `~/Library/Application Support/bitwerk` |
//! | Linux | `$XDG_DATA_HOME/bitwerk`, else `~/.local/share/bitwerk` |
//! | Windows | `%APPDATA%\bitwerk` |
//!
//! `BITWERK_DATA_DIR` (an absolute path) replaces it, so that automation
//! and tests never touch the real one; the parts library
//! ([`bw_io::library::user_dir`]) does not follow it. Tests inside this
//! crate use [`Paths::at`].

use std::path::{Path, PathBuf};

/// Environment variable that replaces the data folder.
pub const DATA_DIR_VAR: &str = "BITWERK_DATA_DIR";

/// bitwerk's data folder. Nothing is created until something is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    data: PathBuf,
}

impl Paths {
    /// The folder of this user (`None`: no home or data folder is set).
    #[must_use]
    pub fn from_env() -> Option<Self> {
        Self::choose(std::env::var_os(DATA_DIR_VAR).map(PathBuf::from), bw_io::library::user_dir().as_deref())
    }

    /// `parts` is the library folder, which sits directly in the data
    /// folder: the rules of each system are in one place.
    fn choose(replacement: Option<PathBuf>, parts: Option<&Path>) -> Option<Self> {
        match replacement.filter(|p| p.is_absolute()) {
            Some(p) => Some(Self::at(p)),
            None => parts.and_then(Path::parent).map(Self::at),
        }
    }

    #[must_use]
    pub fn at(data: impl Into<PathBuf>) -> Self {
        Self { data: data.into() }
    }

    /// The data folder itself.
    #[must_use]
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// Recovery files (see [`crate::recovery`]).
    #[must_use]
    pub fn recovery(&self) -> PathBuf {
        self.data.join("recovery")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_folder_holds_the_parts_library_unless_replaced() {
        let base = std::env::temp_dir();
        let parts = base.join("bitwerk").join("Parts");
        let usual = Paths::choose(None, Some(&parts)).expect("a folder");
        assert_eq!(usual.data(), base.join("bitwerk"));
        assert_eq!(usual.recovery(), base.join("bitwerk").join("recovery"));
        assert_eq!(Paths::choose(Some(base.join("x")), Some(&parts)), Some(Paths::at(base.join("x"))));
        // A relative replacement would depend on the current folder.
        assert_eq!(Paths::choose(Some("x".into()), Some(&parts)), Some(usual));
        assert_eq!(Paths::choose(None, None), None);
    }
}
