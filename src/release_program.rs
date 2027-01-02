//! The programs in a release archive of zed.

/// A program of the release archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Program {
    Zed,
    ZedBinary,
}

impl Program {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Zed => "zed",
            Self::ZedBinary => "zed-binary",
        }
    }

    pub(crate) const fn file_name(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Self::Zed, true) => "zed.exe",
            (Self::ZedBinary, true) => "zed-binary.exe",
            (_, false) => self.name(),
        }
    }
}
