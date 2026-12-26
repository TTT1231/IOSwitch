//! Windows 自带的 SQLite，只用来改浏览器和 Codex 自己的库。

use std::{
    ffi::{CString, c_char, c_int, c_void},
    path::Path,
    ptr,
};

/// 语句有错，例如没有这张表
pub const ERROR: i32 = 1;

#[link(name = "winsqlite3", kind = "raw-dylib")]
unsafe extern "system" {
    fn sqlite3_open(file: *const c_char, db: *mut *mut c_void) -> c_int;
    fn sqlite3_exec(
        db: *mut c_void,
        sql: *const c_char,
        row: *const c_void,
        data: *mut c_void,
        error: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
}

/// 依次执行几条语句，文件不存在时新建。失败时返回 SQLite 的错误码
pub fn run(file: &Path, sql: &str) -> Result<(), i32> {
    let text = |text: &str| CString::new(text).map_err(|_| ERROR);
    let (name, sql) = (text(file.to_str().ok_or(ERROR)?)?, text(sql)?);
    let mut db = ptr::null_mut();
    // SAFETY: 两个字符串在调用期间有效。打开失败时 db 也要关，为空时关闭什么都不做；
    // 没提交的改动在关闭时退回
    let code = unsafe {
        let mut code = sqlite3_open(name.as_ptr(), &mut db);
        if code == 0 {
            code = sqlite3_exec(
                db,
                sql.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
        sqlite3_close(db);
        code
    };
    match code {
        0 => Ok(()),
        code => Err(code),
    }
}
