#![allow(clippy::all)]
#![allow(dead_code)]
#![allow(unused)]
#![allow(unused_imports)]
#![allow(unused_variables)]
#![allow(unexpected_cfgs)]
#![allow(mismatched_lifetime_syntaxes)]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FileTime(u64);

impl FileTime {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn to_raw(self) -> u64 {
        self.0
    }
}

impl From<u64> for FileTime {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<FileTime> for u64 {
    fn from(value: FileTime) -> Self {
        value.0
    }
}

impl From<SystemTime> for FileTime {
    fn from(value: SystemTime) -> Self {
        let secs = value
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self(secs)
    }
}

impl From<FileTime> for SystemTime {
    fn from(value: FileTime) -> Self {
        UNIX_EPOCH + Duration::from_secs(value.0)
    }
}
