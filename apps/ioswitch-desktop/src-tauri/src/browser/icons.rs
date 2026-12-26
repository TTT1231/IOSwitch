//! 默认收藏的图标。浏览器只在用户打开过网站后才有图标，这里提前放进它的图标库。
//! 只在这个目录没有浏览器运行时写。

use std::{
    ffi::{CString, c_char, c_int, c_void},
    fmt::Write,
    io,
    path::Path,
    ptr,
};

/// 收藏的网址，和图标原来的网址、16 和 32 像素的图
pub struct Icon {
    pub page: &'static str,
    pub url: &'static str,
    pub images: [&'static [u8]; 2],
}

/// 和 Edge、Chrome 新建的图标库一样。已经有的不动，旧版本由浏览器自己升级
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
INSERT OR IGNORE INTO meta VALUES('version','9'),('last_compatible_version','9');
CREATE TABLE IF NOT EXISTS icon_mapping(id INTEGER PRIMARY KEY,page_url LONGVARCHAR NOT NULL,icon_id INTEGER,page_url_type INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS favicons(id INTEGER PRIMARY KEY,url LONGVARCHAR NOT NULL,icon_type INTEGER DEFAULT 1);
CREATE TABLE IF NOT EXISTS favicon_bitmaps(id INTEGER PRIMARY KEY,icon_id INTEGER NOT NULL,last_updated INTEGER DEFAULT 0,image_data BLOB,width INTEGER DEFAULT 0,height INTEGER DEFAULT 0,last_requested INTEGER DEFAULT 0);
CREATE INDEX IF NOT EXISTS icon_mapping_page_url_idx ON icon_mapping(page_url);
CREATE INDEX IF NOT EXISTS icon_mapping_icon_id_idx ON icon_mapping(icon_id);
CREATE INDEX IF NOT EXISTS favicons_url ON favicons(url);
CREATE INDEX IF NOT EXISTS favicon_bitmaps_icon_id ON favicon_bitmaps(icon_id);
";

/// 浏览器已经有图标的网站不动。更新时间留 0，用户打开网站后换成网站当时的图标
pub fn add(file: &Path, icons: &[Icon]) -> io::Result<()> {
    let mut sql = format!("BEGIN IMMEDIATE;{SCHEMA}");
    for Icon { page, url, images } in icons {
        let icon = format!("(SELECT min(id) FROM favicons WHERE url='{url}')");
        let _ = write!(
            sql,
            "INSERT INTO favicons(url) SELECT '{url}' WHERE {icon} IS NULL;"
        );
        let mut separator = "INSERT INTO favicon_bitmaps(icon_id,image_data,width,height)";
        for (image, size) in images.iter().zip([16, 32]) {
            let _ = write!(sql, "{separator} SELECT {icon},x'");
            for byte in *image {
                let _ = write!(sql, "{byte:02x}");
            }
            let _ = write!(
                sql,
                "',{size},{size} WHERE NOT EXISTS(SELECT 1 FROM favicon_bitmaps WHERE icon_id={icon})"
            );
            separator = " UNION ALL";
        }
        let _ = write!(
            sql,
            ";INSERT INTO icon_mapping(page_url,icon_id) SELECT '{page}',{icon} \
             WHERE NOT EXISTS(SELECT 1 FROM icon_mapping WHERE page_url='{page}');"
        );
    }
    sql.push_str("COMMIT;");
    run(file, &sql)
}

// Windows 自带的 SQLite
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

fn run(file: &Path, sql: &str) -> io::Result<()> {
    let name = file.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let (name, sql) = (CString::new(name)?, CString::new(sql)?);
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
        code => Err(io::Error::other(format!("图标库写不进去（{code}）"))),
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process};

    use super::*;

    #[test]
    fn icons_are_added_once_and_existing_ones_stay() {
        let dir = env::temp_dir().join(format!("ioswitch-图标-{}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Favicons");
        let icon = |page, url| Icon {
            page,
            url,
            images: [b"small", b"large"],
        };
        // 数目不对时约束不通过，执行失败
        let count = |from: &str, expected: u32| {
            let sql = format!(
                "CREATE TEMP TABLE c(n CHECK(n={expected}));INSERT INTO c SELECT count(*) FROM {from};"
            );
            run(&file, &sql).unwrap_or_else(|error| panic!("{from} 不是 {expected}：{error}"));
        };
        add(&file, &[icon("https://a/", "https://a/i")]).unwrap();
        // 用户打开过网站，图标已经换了
        run(&file, "UPDATE favicon_bitmaps SET image_data=x'01';").unwrap();
        let both = [
            icon("https://a/", "https://a/i"),
            icon("https://b/", "https://b/i"),
        ];
        add(&file, &both).unwrap();
        add(&file, &both).unwrap();
        count("favicons", 2);
        count("icon_mapping", 2);
        count("favicon_bitmaps", 4);
        count("favicon_bitmaps WHERE image_data=x'01'", 2);
        count(
            "icon_mapping m JOIN favicon_bitmaps b USING(icon_id) \
             WHERE page_url='https://b/' AND width=32 AND image_data=CAST('large' AS BLOB)",
            1,
        );
        // 坏了的库报错，不动文件
        fs::write(&file, "坏了".repeat(1000)).unwrap();
        assert!(add(&file, &both).is_err());
        assert_eq!(fs::read(&file).unwrap(), "坏了".repeat(1000).as_bytes());
        fs::remove_dir_all(dir).unwrap();
    }
}
