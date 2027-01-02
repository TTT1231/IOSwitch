//! 日志文件：`<分类>/<分类>-<UTC 日期>-<编号>.jsonl`。几个进程可以同时写。

use std::{
    collections::HashMap,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use crate::event::{Category, today};

/// 别的进程正在写时最多等多久
const LOCK: Duration = Duration::from_secs(2);

pub(crate) struct Files {
    dir: PathBuf,
    /// 单个文件最多多少字节
    limit: u64,
    /// 各分类上次写的文件，和写完时的大小
    last: HashMap<Category, (PathBuf, u64)>,
}

/// 拿着它的时候别的进程不写
pub(crate) struct Turn {
    _lock: File,
}

struct Target {
    path: PathBuf,
    file: File,
    size: u64,
    /// 原来的文件末尾是坏的，不再往里写
    sealed: bool,
}

impl Files {
    pub fn new(dir: PathBuf, limit: u64) -> Self {
        Self {
            dir,
            limit,
            last: HashMap::new(),
        }
    }

    pub fn turn(&self) -> io::Result<Turn> {
        fs::create_dir_all(&self.dir)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("write.lock"))?;
        let end = Instant::now() + LOCK;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Turn { _lock: file }),
                Err(TryLockError::Error(error)) => return Err(error),
                Err(TryLockError::WouldBlock) if Instant::now() >= end => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// 追加一整行。返回有没有封存一个末尾损坏的文件
    pub fn append(&mut self, _: &Turn, category: Category, line: &[u8]) -> io::Result<bool> {
        let need = line.len() as u64;
        let mut target = self.pick(category, need)?;
        // 没写完的话末尾就是坏的，忘掉大小，下次重新核对
        self.last.remove(&category);
        target.file.write_all(line)?;
        self.last
            .insert(category, (target.path, target.size + need));
        Ok(target.sealed)
    }

    /// 放得下这一行的文件：上次写的，或者最新的，都不行就新建
    fn pick(&self, category: Category, need: u64) -> io::Result<Target> {
        if let Some((path, size)) = self.last.get(&category)
            && size + need <= self.limit
            && let Ok(file) = open(path)
            && file.metadata()?.len() == *size
        {
            return Ok(Target {
                path: path.clone(),
                file,
                size: *size,
                sealed: false,
            });
        }
        let dir = self.dir.join(category.name());
        fs::create_dir_all(&dir)?;
        let mut latest = None;
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name();
            latest = latest.max(name.to_str().and_then(|name| parse(category, name)));
        }
        let (mut date, mut number, mut sealed) = (today(), 1, false);
        if let Some((last_date, last_number)) = latest {
            let path = dir.join(name(category, &last_date, last_number));
            let mut file = open(&path)?;
            let size = file.metadata()?.len();
            if size + need <= self.limit {
                if whole(&mut file)? {
                    return Ok(Target {
                        path,
                        file,
                        size,
                        sealed,
                    });
                }
                sealed = true;
            }
            // 系统时间往回调过时沿用原来的日期，新建的才总是最新的
            if last_date >= date {
                (date, number) = (last_date, last_number.saturating_add(1));
            }
        }
        let path = dir.join(name(category, &date, number));
        let file = File::options().append(true).create_new(true).open(&path)?;
        Ok(Target {
            path,
            file,
            size: 0,
            sealed,
        })
    }
}

fn open(path: &Path) -> io::Result<File> {
    File::options().read(true).append(true).open(path)
}

fn name(category: Category, date: &str, number: u32) -> String {
    format!("{}-{date}-{number:03}.jsonl", category.name())
}

pub(crate) fn parse(category: Category, name: &str) -> Option<(String, u32)> {
    let rest = name.strip_prefix(category.name())?.strip_prefix('-')?;
    let (date, number) = rest.strip_suffix(".jsonl")?.rsplit_once('-')?;
    let dated = date.len() == 10 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    dated.then_some((date.into(), number.parse().ok()?))
}

/// 最后一行写完整了。程序写到一半被结束、电脑断电，都会留下半行
fn whole(file: &mut File) -> io::Result<bool> {
    let mut bytes = vec![];
    file.read_to_end(&mut bytes)?;
    let Some(text) = bytes.strip_suffix(b"\n") else {
        return Ok(bytes.is_empty());
    };
    let line = text.rsplit(|byte| *byte == b'\n').next().unwrap_or(text);
    Ok(serde_json::from_slice::<serde_json::Map<_, _>>(line).is_ok())
}

/// 这个目录所在的磁盘，当前用户还能用多少字节
#[cfg(windows)]
pub(crate) fn free(dir: &Path) -> io::Result<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: 路径以 0 结尾，输出指针有效，不要的两项传空
    let ok =
        unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, ptr::null_mut(), ptr::null_mut()) };
    match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(free),
    }
}

#[cfg(not(windows))]
pub(crate) fn free(_: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &[u8] = b"{\"n\":1}\n";

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let id = getrandom::u64().unwrap();
            let dir = std::env::temp_dir().join(format!("ioswitch-log-{id:x}"));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn files(&self) -> Files {
            Files::new(self.0.clone(), 40)
        }

        fn put(&self, name: &str, text: &[u8]) {
            fs::create_dir_all(self.0.join("runtime")).unwrap();
            fs::write(self.0.join("runtime").join(name), text).unwrap();
        }

        /// 文件名和大小，按名字排
        fn list(&self) -> Vec<(String, u64)> {
            let mut all: Vec<_> = fs::read_dir(self.0.join("runtime"))
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let size = entry.metadata().unwrap().len();
                    (entry.file_name().into_string().unwrap(), size)
                })
                .collect();
            all.sort();
            all
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn append(files: &mut Files) -> bool {
        let turn = files.turn().unwrap();
        files.append(&turn, Category::Runtime, LINE).unwrap()
    }

    fn today_as(number: &str) -> String {
        format!("runtime-{}-{number}.jsonl", today())
    }

    #[test]
    fn fills_a_file_exactly_then_starts_the_next() {
        let dir = Dir::new();
        // 每次都重新打开，和重启软件一样
        for _ in 0..6 {
            assert!(!append(&mut dir.files()));
        }
        assert_eq!(dir.list(), [(today_as("001"), 40), (today_as("002"), 8)]);
    }

    #[test]
    fn keeps_using_an_older_file_that_has_room() {
        let dir = Dir::new();
        dir.put("runtime-2020-01-02-999.jsonl", LINE);
        append(&mut dir.files());
        assert_eq!(
            dir.list(),
            [("runtime-2020-01-02-999.jsonl".to_string(), 16)]
        );
    }

    /// 编号按大小比，不按文字比；时间往回调过也不会每次都新建
    #[test]
    fn numbers_go_past_999_and_survive_the_clock_moving_back() {
        let dir = Dir::new();
        dir.put("runtime-2999-01-01-999.jsonl", &LINE.repeat(5));
        dir.put("runtime-2999-01-01-1000.jsonl", &LINE.repeat(5));
        dir.put("runtime-notes.jsonl", b"?");
        for _ in 0..2 {
            append(&mut dir.files());
        }
        let list = dir.list();
        assert!(list.contains(&("runtime-2999-01-01-1001.jsonl".into(), 16)));
        assert_eq!(list.len(), 4);
    }

    #[test]
    fn a_broken_tail_is_sealed_and_left_as_it_is() {
        for broken in [&b"{\"n\":1}\n{\"n\""[..], b"{\"n\":1}\n{\"n\"\n", b"\0\0\0"] {
            let dir = Dir::new();
            dir.put(&today_as("001"), broken);
            assert!(append(&mut dir.files()));
            assert!(!append(&mut dir.files()));
            let kept = fs::read(dir.0.join("runtime").join(today_as("001"))).unwrap();
            assert_eq!(kept, broken);
            assert_eq!(dir.list()[1], (today_as("002"), 16));
        }
    }

    /// 别的进程也在写，或者用户把文件删了
    #[test]
    fn notices_what_happened_to_the_file_it_was_using() {
        let dir = Dir::new();
        let (mut one, mut two) = (dir.files(), dir.files());
        for _ in 0..3 {
            append(&mut one);
            append(&mut two);
        }
        assert_eq!(dir.list(), [(today_as("001"), 40), (today_as("002"), 8)]);
        fs::remove_dir_all(dir.0.join("runtime")).unwrap();
        append(&mut one);
        assert_eq!(dir.list(), [(today_as("001"), 8)]);
    }
}
