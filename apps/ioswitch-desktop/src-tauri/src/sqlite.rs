//! Windows 自带的 SQLite，用来改浏览器和 Codex 自己的库，读 Antigravity 的对话记录。

use std::{
    ffi::{CString, c_char, c_int, c_void},
    path::Path,
    ptr, slice,
};

/// 语句有错，例如没有这张表
pub const ERROR: i32 = 1;
const ROW: i32 = 100;
const DONE: i32 = 101;
const READ_ONLY: i32 = 1;
/// 正好在写时等多久，毫秒
const BUSY: i32 = 1000;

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
    fn sqlite3_open_v2(
        file: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        size: c_int,
        statement: *mut *mut c_void,
        rest: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_int64(statement: *mut c_void, at: c_int, value: i64) -> c_int;
    fn sqlite3_step(statement: *mut c_void) -> c_int;
    fn sqlite3_column_int64(statement: *mut c_void, at: c_int) -> i64;
    fn sqlite3_column_text(statement: *mut c_void, at: c_int) -> *const c_char;
    fn sqlite3_column_blob(statement: *mut c_void, at: c_int) -> *const c_void;
    fn sqlite3_column_bytes(statement: *mut c_void, at: c_int) -> c_int;
    fn sqlite3_finalize(statement: *mut c_void) -> c_int;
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

/// 只读打开的库，别的程序可以同时在用
pub struct Reader(*mut c_void);

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: 只在这里关闭一次，语句都已经结束
        unsafe { sqlite3_close(self.0) };
    }
}

impl Reader {
    pub fn open(file: &Path) -> Result<Self, i32> {
        let name = CString::new(file.to_str().ok_or(ERROR)?).map_err(|_| ERROR)?;
        let mut db = ptr::null_mut();
        // SAFETY: 文件名在调用期间有效。打开失败时也由 Drop 关闭
        let code = unsafe { sqlite3_open_v2(name.as_ptr(), &mut db, READ_ONLY, ptr::null()) };
        let reader = Self(db);
        if code != 0 {
            return Err(code);
        }
        // SAFETY: 已经打开
        unsafe { sqlite3_busy_timeout(reader.0, BUSY) };
        Ok(reader)
    }

    /// 每行是一个数字和一段二进制，语句里的 `?1` 是 `value`
    pub fn rows(&self, sql: &str, value: i64, mut each: impl FnMut(i64, &[u8])) -> Result<(), i32> {
        let sql = CString::new(sql).map_err(|_| ERROR)?;
        let mut statement = ptr::null_mut();
        // SAFETY: 语句字符串在调用期间有效。二进制只在下一次 step 之前用
        unsafe {
            let code =
                sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut statement, ptr::null_mut());
            if code != 0 {
                return Err(code);
            }
            sqlite3_bind_int64(statement, 1, value);
            let code = loop {
                let code = sqlite3_step(statement);
                if code != ROW {
                    break code;
                }
                let data = sqlite3_column_blob(statement, 1);
                let size = sqlite3_column_bytes(statement, 1);
                let data = if data.is_null() {
                    &[]
                } else {
                    slice::from_raw_parts(data.cast::<u8>(), size as usize)
                };
                each(sqlite3_column_int64(statement, 0), data);
            };
            sqlite3_finalize(statement);
            if code == DONE { Ok(()) } else { Err(code) }
        }
    }

    /// 每行是三个文本列和一段二进制，给只读查询 Chromium Cookies 用
    pub fn cookie_rows(
        &self,
        sql: &str,
        mut each: impl FnMut(&str, &str, &str, &[u8]),
    ) -> Result<(), i32> {
        let sql = CString::new(sql).map_err(|_| ERROR)?;
        let mut statement = ptr::null_mut();
        // SAFETY: 语句字符串在调用期间有效；列切片只在下一次 step 之前使用
        unsafe {
            let code =
                sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut statement, ptr::null_mut());
            if code != 0 {
                return Err(code);
            }
            let text = |stmt: *mut c_void, col: c_int| -> String {
                let ptr = sqlite3_column_text(stmt, col);
                let size = sqlite3_column_bytes(stmt, col);
                if ptr.is_null() || size <= 0 {
                    return String::new();
                }
                let bytes = slice::from_raw_parts(ptr.cast::<u8>(), size as usize);
                String::from_utf8_lossy(bytes).into_owned()
            };
            let code = loop {
                let code = sqlite3_step(statement);
                if code != ROW {
                    break code;
                }
                let host = text(statement, 0);
                let name = text(statement, 1);
                let value = text(statement, 2);
                let blob = sqlite3_column_blob(statement, 3);
                let size = sqlite3_column_bytes(statement, 3);
                let data = if blob.is_null() || size <= 0 {
                    &[]
                } else {
                    slice::from_raw_parts(blob.cast::<u8>(), size as usize)
                };
                each(&host, &name, &value, data);
            };
            sqlite3_finalize(statement);
            if code == DONE { Ok(()) } else { Err(code) }
        }
    }
}
