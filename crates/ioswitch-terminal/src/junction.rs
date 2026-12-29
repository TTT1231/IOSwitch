//! 指向另一个文件夹的链接。符号链接要管理员才能建，所以用目录联接。

use std::{
    ffi::OsStr,
    fs, io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr,
};

use windows_sys::Win32::{
    Foundation::GENERIC_WRITE,
    Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
    System::IO::DeviceIoControl,
};

/// 让 `at` 指向 `to`。已经指着的不动，指着别处的改过来；是里面有东西的文件夹时不动它，返回错误
pub fn point(at: &Path, to: &Path) -> io::Result<()> {
    if fs::read_link(at).is_ok_and(|now| now == to) {
        return Ok(());
    }
    match fs::remove_dir(at) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => fs::create_dir_all(at)?,
    }
    set(at, to).inspect_err(|_| {
        let _ = fs::remove_dir(at);
    })
}

/// 让空文件夹 `at` 指向 `to`
fn set(at: &Path, to: &Path) -> io::Result<()> {
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const MOUNT_POINT: u32 = 0xA000_0003;
    let folder = fs::File::options()
        .access_mode(GENERIC_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(at)?;
    let bytes =
        |text: &OsStr| -> Vec<u8> { text.encode_wide().flat_map(u16::to_le_bytes).collect() };
    let shown = bytes(to.as_os_str());
    let real = [bytes(OsStr::new(r"\??\")), shown.clone()].concat();
    let size = |text: usize| u16::try_from(text).map_err(|_| io::ErrorKind::InvalidInput);
    // 两个路径的位置和长度，再是路径，都以 0 结尾
    let head = [
        0,
        size(real.len())?,
        size(real.len() + 2)?,
        size(shown.len())?,
    ];
    let rest = [&real[..], &[0, 0], &shown[..], &[0, 0]].concat();
    let mut data = MOUNT_POINT.to_le_bytes().to_vec();
    data.extend(size(8 + rest.len())?.to_le_bytes());
    data.extend([0, 0]);
    data.extend(head.into_iter().flat_map(u16::to_le_bytes));
    data.extend(rest);
    let mut returned = 0;
    // SAFETY: 句柄有效，输入缓冲区的长度如实传入，没有输出
    let done = unsafe {
        DeviceIoControl(
            folder.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    match done {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}
