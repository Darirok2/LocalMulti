#![allow(clippy::all)]
#![allow(dead_code)]
#![allow(unused)]

use std::fs::File;
use std::io;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy)]
pub struct FileTime(#[allow(dead_code)] SystemTime);

impl FileTime {
    pub fn from_system_time(t: SystemTime) -> Self {
        Self(t)
    }
}

pub fn set_file_handle_times(
    _file: &File,
    _atime: Option<FileTime>,
    _mtime: Option<FileTime>,
    _ctime: Option<FileTime>,
) -> io::Result<()> {
    Ok(())
}
