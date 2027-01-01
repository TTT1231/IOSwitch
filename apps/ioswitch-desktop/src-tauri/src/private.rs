//! 数据目录里存着订阅地址和密钥，只留给当前用户和系统。上级目录可能给别的账户开过权限，
//! 例如 Codex 沙箱的用户组，所以数据目录不再继承它，里面已有的文件逐个去掉别的账户。
//! 账号数据里有登录，也不给别的账户，但浏览器、Codex 和虚拟机自己加的权限要留着。

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    fs, io,
    mem::zeroed,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr, thread,
};

use ioswitch_terminal::process;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION_DS, AddAce,
        Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
            SDDL_REVISION_1,
        },
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetSidIdentifierAuthority,
        GetSidSubAuthority, INHERIT_ONLY_ACE, InitializeAcl, InitializeSecurityDescriptor,
        LookupAccountSidW, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
        SECURITY_DESCRIPTOR, SetKernelObjectSecurity, SetSecurityDescriptorControl,
        SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    },
    Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL,
        WRITE_DAC, WRITE_OWNER,
    },
};

/// 用户自己留的旧备份，权限也不动
const BACKUPS: [&str; 2] = ["before-accept-", "before-move-"];

const LOGS: &str = "logs";

const ALLOW: u8 = 0;
const DENY: u8 = 1;
/// 应用容器的 SID（S-1-15-…）。浏览器的沙箱进程靠它读写缓存，它不是另一个账户，
/// 用户本人进不去的地方它也进不去
const APP_PACKAGE: [u8; 6] = [0, 0, 0, 0, 0, 15];
/// 普通账户和组的 SID（S-1-5-21-…）
const NT: [u8; 6] = [0, 0, 0, 0, 0, 5];
const ACCOUNT: u32 = 21;
/// 每个人、登录过的人和全部用户
const EVERYONE: [&str; 3] = ["S-1-1-0", "S-1-5-11", "S-1-5-32-545"];

/// 收紧数据目录和里面已有的文件，之后新建的自动继承。个别文件改不了不影响其余的，返回第一个错误。
/// `logs` 只改文件夹自己，里面的交给 [`tighten_logs`]
pub fn tighten(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let accounts = Accounts::new(Rule::Private)?;
    // 先改目录再列出内容，中间新建的文件已经继承了新的权限
    accounts.fix(dir, true, true)?;
    let mut first = Ok(());
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let folder = entry.file_type()?.is_dir();
        if !(folder && BACKUPS.iter().any(|backup| name.starts_with(backup))) {
            match folder && name == LOGS {
                true => first = first.and(accounts.fix(&entry.path(), true, false).map(|_| ())),
                false => accounts.walk(&entry.path(), folder, &mut first),
            }
        }
    }
    first
}

/// 收紧已有的日志文件
pub fn tighten_logs(logs: &Path) -> io::Result<()> {
    let mut first = Ok(());
    if logs.is_dir() {
        Accounts::new(Rule::Private)?.walk(logs, true, &mut first);
    }
    first
}

/// 账号数据里去掉别的账户的权限。Codex 沙箱会给用户目录下的每个文件夹开权限，里面的登录就能被它的命令读到。
/// 只看位置本身和每个账号的文件夹，真有才在后台把里面的也收回来
pub fn evict(root: &Path) {
    let found = || -> io::Result<bool> {
        let accounts = Accounts::new(Rule::NoOthers)?;
        let mut found = accounts.fix(root, true, false)?;
        for entry in fs::read_dir(root)?.flatten() {
            let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            found |= folder && accounts.fix(&entry.path(), true, false).unwrap_or(false);
        }
        Ok(found)
    };
    if !found().unwrap_or(false) {
        return;
    }
    let root: PathBuf = root.into();
    thread::spawn(move || {
        if let Ok(accounts) = Accounts::new(Rule::NoOthers) {
            accounts.walk(&root, true, &mut Ok(()));
        }
    });
}

/// 只有本人能用：不继承上级，也不给系统和管理员。Codex 的后台服务只认这样的文件夹
pub fn is_sole(path: &Path) -> io::Result<bool> {
    let folder = fs::symlink_metadata(path)?.is_dir();
    let now = read(&open_itself(path, READ_CONTROL)?)?;
    let sole = Sole::new(folder)?;
    // SAFETY: 两个都是完整的描述符，用完才释放
    Ok(unsafe { only_entry(now.as_ptr().cast_mut().cast()) == only_entry(sole.0) })
}

/// 改成只有本人能用。只改它自己，里面已有的不动
pub fn make_sole(path: &Path) -> io::Result<()> {
    let sole = Sole::new(fs::symlink_metadata(path)?.is_dir())?;
    let file = open_itself(path, READ_CONTROL | WRITE_DAC | WRITE_OWNER)?;
    let parts = DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION;
    // SAFETY: 句柄和描述符在调用期间有效
    if unsafe { SetKernelObjectSecurity(file.as_raw_handle(), parts, sole.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// 链接打开的是它自己
fn open_itself(path: &Path, access: u32) -> io::Result<fs::File> {
    fs::File::options()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// 只有本人能用的权限
struct Sole(PSECURITY_DESCRIPTOR);

impl Sole {
    fn new(folder: bool) -> io::Result<Self> {
        let user = process::user_sid()?;
        let inherit = if folder { "OICI" } else { "" };
        let text: Vec<u16> = format!("O:{user}D:P(A;{inherit};FA;;;{user})")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: 字符串以 0 结尾，成功后由 Drop 释放
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }
}

impl Drop for Sole {
    fn drop(&mut self) {
        // SAFETY: 由系统分配
        unsafe { LocalFree(self.0) };
    }
}

/// 不继承上级、只有一条权限时，返回所有者和这一条
///
/// # Safety
/// `descriptor` 要完整有效，返回的内容指在它里面
unsafe fn only_entry<'a>(descriptor: PSECURITY_DESCRIPTOR) -> Option<(&'a [u8], &'a [u8])> {
    let (mut control, mut revision, mut present, mut defaulted) = (0, 0, 0, 0);
    let (mut dacl, mut owner) = (ptr::null_mut::<ACL>(), ptr::null_mut());
    let mut ace = ptr::null_mut();
    // SAFETY: 调用者保证描述符有效，长度由系统写在里面
    unsafe {
        let found = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0
            && control & SE_DACL_PROTECTED != 0
            && GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) != 0
            && present != 0
            && !dacl.is_null()
            && (*dacl).AceCount == 1
            && GetAce(dacl, 0, &mut ace) != 0
            && GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) != 0
            && !owner.is_null();
        found.then(|| {
            let size = usize::from((*ace.cast::<ACE_HEADER>()).AceSize);
            (
                std::slice::from_raw_parts(owner.cast::<u8>(), GetLengthSid(owner) as usize),
                std::slice::from_raw_parts(ace.cast::<u8>(), size),
            )
        })
    }
}

/// 留下谁的权限
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// 只留本人、系统和应用容器
    Private,
    /// 只去掉电脑上别的账户。认不出是谁的留着：Codex 沙箱给命令用的、虚拟机的都不是账户
    NoOthers,
}

struct Sid(PSID);

impl Sid {
    fn new(text: &str) -> io::Result<Self> {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut sid = ptr::null_mut();
        // SAFETY: 字符串以 0 结尾，成功后由 Drop 释放
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sid))
    }

    fn is(&self, other: PSID) -> bool {
        // SAFETY: 两边都是有效的 SID
        unsafe { EqualSid(self.0, other) != 0 }
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: 由 ConvertStringSidToSidW 分配
        unsafe { LocalFree(self.0) };
    }
}

struct Accounts {
    rule: Rule,
    user: Sid,
    system: Sid,
    admins: Sid,
    everyone: Vec<Sid>,
    /// 查过的。查一次可能要问域控制器
    known: RefCell<HashMap<Vec<u8>, bool>>,
}

impl Accounts {
    fn new(rule: Rule) -> io::Result<Self> {
        Ok(Self {
            rule,
            user: Sid::new(&process::user_sid()?)?,
            system: Sid::new("S-1-5-18")?,
            admins: Sid::new("S-1-5-32-544")?,
            everyone: EVERYONE
                .map(Sid::new)
                .into_iter()
                .collect::<io::Result<_>>()?,
            known: RefCell::default(),
        })
    }

    /// 是电脑上别的账户或组，或者谁都算
    fn other(&self, sid: PSID) -> bool {
        if self.user.is(sid) {
            return false;
        }
        if self.everyone.iter().any(|own| own.is(sid)) {
            return true;
        }
        // SAFETY: `sid` 有效，长度由系统给出
        let bytes = unsafe {
            if (*GetSidIdentifierAuthority(sid)).Value != NT
                || *GetSidSubAuthority(sid, 0) != ACCOUNT
            {
                return false;
            }
            std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize)
        };
        *self
            .known
            .borrow_mut()
            .entry(bytes.to_vec())
            .or_insert_with(|| exists(sid))
    }

    fn keeps(&self, sid: PSID) -> bool {
        match self.rule {
            // SAFETY: `sid` 有效
            Rule::Private => unsafe {
                self.user.is(sid)
                    || self.system.is(sid)
                    || (*GetSidIdentifierAuthority(sid)).Value == APP_PACKAGE
            },
            Rule::NoOthers => !self.other(sid),
        }
    }

    fn walk(&self, path: &Path, folder: bool, first: &mut io::Result<()>) {
        let mut note = |result: io::Result<bool>| match result {
            // 浏览器的缓存随时会删
            Err(error) if error.kind() != io::ErrorKind::NotFound && first.is_ok() => {
                *first = Err(error);
            }
            _ => {}
        };
        note(self.fix(path, folder, false));
        // 链接只改它自己，不跟过去。`is_dir` 对链接是 false
        if !folder {
            return;
        }
        match fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                    self.walk(&entry.path(), folder, first);
                }
            }
            Err(error) => note(Err(error)),
        }
    }

    /// 去掉别的账户的权限，其余的原样保留，返回改没改。`root` 是数据目录本身，不再继承上级
    fn fix(&self, path: &Path, folder: bool, root: bool) -> io::Result<bool> {
        let open = |access| {
            let link = if root {
                0
            } else {
                FILE_FLAG_OPEN_REPARSE_POINT
            };
            fs::File::options()
                .access_mode(access)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | link)
                .open(path)
        };
        let old = read(&open(READ_CONTROL)?)?;
        let descriptor = old.as_ptr().cast_mut().cast::<c_void>();
        let (mut control, mut revision, mut present, mut defaulted) = (0, 0, 0, 0);
        let (mut dacl, mut owner) = (ptr::null_mut::<ACL>(), ptr::null_mut());
        // SAFETY: `old` 是系统返回的完整描述符，取出的指针都指在它里面
        unsafe {
            if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
                || GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
                    == 0
                || GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        // 没有 DACL 等于谁都能访问
        let open_to_all = present == 0 || dacl.is_null();
        let protected = control & SE_DACL_PROTECTED != 0;

        let mut kept = vec![];
        let mut dropped = open_to_all;
        let mut own = false;
        if !open_to_all {
            // SAFETY: 编号不超过 AceCount，每一条的长度由系统写在开头
            unsafe {
                for index in 0..u32::from((*dacl).AceCount) {
                    let mut ace = ptr::null_mut();
                    if GetAce(dacl, index, &mut ace) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let header = &*ace.cast::<ACE_HEADER>();
                    let entry = ace.cast::<ACCESS_ALLOWED_ACE>();
                    let keep = match header.AceType {
                        DENY => true,
                        ALLOW => {
                            let sid: PSID = ptr::addr_of_mut!((*entry).SidStart).cast();
                            let user = self.user.is(sid);
                            own |= user
                                && (*entry).Mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS
                                && u32::from(header.AceFlags) & INHERIT_ONLY_ACE == 0;
                            self.keeps(sid)
                        }
                        _ => false,
                    };
                    if keep {
                        let size = usize::from(header.AceSize);
                        kept.push(std::slice::from_raw_parts(ace.cast::<u8>(), size));
                    } else {
                        dropped = true;
                    }
                }
            }
        }
        // 所有者随时能把权限改回来。管理员本来就能，不用换
        let stranger = owner.is_null()
            || match self.rule {
                Rule::Private => ![&self.user, &self.system, &self.admins]
                    .iter()
                    .any(|known| known.is(owner)),
                Rule::NoOthers => self.other(owner),
            };
        // 账号数据里有的本来就写得特别，没有别的账户就不动
        let fine = own || self.rule == Rule::NoOthers;
        if !dropped && fine && !stranger && (protected || !root) {
            return Ok(false);
        }

        let fresh = root || !own;
        if root {
            kept.clear();
        }
        // SAFETY: 缓冲区按 u32 对齐并留够长度，描述符引用的内容在调用期间有效
        unsafe {
            let full = size_of::<ACCESS_ALLOWED_ACE>() + 68;
            let size =
                size_of::<ACL>() + kept.iter().map(|ace| ace.len()).sum::<usize>() + 2 * full;
            let mut buffer = vec![0u32; size.div_ceil(4)];
            let acl = buffer.as_mut_ptr().cast::<ACL>();
            let done = |ok| match ok {
                0 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            };
            done(InitializeAcl(acl, size as u32, ACL_REVISION_DS))?;
            for ace in &kept {
                let len = ace.len() as u32;
                done(AddAce(
                    acl,
                    ACL_REVISION_DS,
                    u32::MAX,
                    ace.as_ptr().cast(),
                    len,
                ))?;
            }
            if fresh {
                let flags = if folder {
                    OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
                } else {
                    0
                };
                for sid in [&self.system, &self.user] {
                    done(windows_sys::Win32::Security::AddAccessAllowedAceEx(
                        acl,
                        ACL_REVISION_DS,
                        flags,
                        FILE_ALL_ACCESS,
                        sid.0,
                    ))?;
                }
            }
            let mut new: SECURITY_DESCRIPTOR = zeroed();
            let new: *mut c_void = ptr::from_mut(&mut new).cast();
            done(InitializeSecurityDescriptor(new, 1))?;
            done(SetSecurityDescriptorDacl(new, 1, acl, 0))?;
            let protect = if root || protected {
                SE_DACL_PROTECTED
            } else {
                0
            };
            let bits = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ;
            let inherited = SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ;
            done(SetSecurityDescriptorControl(new, bits, protect | inherited))?;
            // 只改这一个对象。icacls 和 SetNamedSecurityInfo 会一直传到旧备份里
            let mut parts = DACL_SECURITY_INFORMATION;
            let mut access = READ_CONTROL | WRITE_DAC;
            if stranger {
                done(SetSecurityDescriptorOwner(new, self.user.0, 0))?;
                parts |= OWNER_SECURITY_INFORMATION;
                access |= WRITE_OWNER;
            }
            let file = open(access)?;
            done(SetKernelObjectSecurity(file.as_raw_handle(), parts, new))?;
        }
        Ok(true)
    }
}

/// 查得到名字，是真的账户或组
fn exists(sid: PSID) -> bool {
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut long, mut wide, mut kind) = (name.len() as u32, domain.len() as u32, 0);
    // SAFETY: `sid` 有效，缓冲区长度如实传入
    unsafe {
        LookupAccountSidW(
            ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut long,
            domain.as_mut_ptr(),
            &mut wide,
            &mut kind,
        ) != 0
    }
}

fn read(file: &fs::File) -> io::Result<Vec<usize>> {
    let parts = DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION;
    let mut buffer = vec![0usize; 128];
    loop {
        let size = size_of_val(&buffer[..]) as u32;
        let mut needed = 0;
        // SAFETY: 缓冲区按指针对齐，长度如实传入
        let ok = unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                parts,
                buffer.as_mut_ptr().cast(),
                size,
                &mut needed,
            )
        };
        if ok != 0 {
            return Ok(buffer);
        }
        let error = io::Error::last_os_error();
        if needed <= size {
            return Err(error);
        }
        buffer = vec![0; (needed as usize).div_ceil(size_of::<usize>())];
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    const USERS: &str = "S-1-5-32-545";
    const PACKAGES: &str = "S-1-15-2-1";

    fn icacls(path: &Path, args: &[&str]) {
        let out = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    /// 查不到名字的编号，icacls 不给加
    fn grant(folder: &Path, sid: &str) {
        let script = "$d = [IO.DirectoryInfo]$env:TARGET; $a = $d.GetAccessControl('Access'); \
            $s = [Security.Principal.SecurityIdentifier]$env:SID; \
            $a.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(\
            $s, 'Modify', 'ContainerInherit, ObjectInherit', 'None', 'Allow')); \
            $d.SetAccessControl($a)";
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .env("TARGET", folder)
            .env("SID", sid)
            .env_remove("PSModulePath")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }

    /// SDDL 里的权限部分
    fn sddl(path: &Path) -> String {
        let script =
            "$a = Get-Acl -LiteralPath $env:TARGET; $a.GetSecurityDescriptorSddlForm('Access')";
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .env("TARGET", path)
            .env_remove("PSModulePath")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().into()
    }

    fn private(path: &Path) {
        let text = sddl(path);
        let mut user = process::user_sid().unwrap();
        // 内置管理员在 SDDL 里写成缩写，GitHub 的机器用的就是它
        if user.ends_with("-500") {
            user = "LA".into();
        }
        assert!(text.contains(&format!(";{user})")), "自己不能访问：{text}");
        for ace in text.split('(').skip(1) {
            let sid = ace.trim_end_matches(')').rsplit(';').next().unwrap();
            assert!(
                [user.as_str(), "SY", "AC"].contains(&sid) || sid.starts_with("S-1-15-"),
                "{} 别的账户能访问：{text}",
                path.display()
            );
        }
    }

    #[test]
    fn data_directory_is_only_for_the_user_and_system() {
        let temp = std::env::temp_dir().join(format!("ioswitch-private-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        let data = temp.join("data");
        let outside = temp.join("outside");
        for dir in [
            "logs",
            "web/cache",
            "secret",
            "before-accept-1",
            "before-move-1/a",
        ] {
            fs::create_dir_all(data.join(dir)).unwrap();
        }
        fs::create_dir_all(&outside).unwrap();
        let files = [
            "profiles.json",
            "logs/mihomo.log",
            "web/cache/x",
            "secret/key",
        ];
        let backups = ["before-accept-1/profiles.json", "before-move-1/a/x"];
        for file in files.iter().chain(&backups) {
            fs::write(data.join(file), "旧的").unwrap();
        }
        fs::write(outside.join("keep"), "").unwrap();
        // 上级给别的账户开了权限，个别文件还单独开过，有的不继承
        icacls(&temp, &["/grant", &format!("*{USERS}:(OI)(CI)M")]);
        icacls(&data.join("logs/mihomo.log"), &["/grant", "*S-1-1-0:R"]);
        icacls(
            &data.join("web/cache"),
            &["/grant", &format!("*{PACKAGES}:(OI)(CI)M")],
        );
        icacls(&data.join("secret"), &["/inheritance:d"]);
        let link = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([data.join("link"), outside.clone()])
            .output()
            .unwrap();
        assert!(link.status.success(), "{link:?}");
        let untouched: Vec<_> = ["before-accept-1", "before-move-1", "before-move-1/a"]
            .iter()
            .chain(&backups)
            .map(|path| data.join(path))
            .chain([outside.clone(), outside.join("keep")])
            .map(|path| (sddl(&path), path))
            .collect();
        assert!(
            untouched.iter().all(|(acl, _)| acl.contains(";BU)")),
            "{untouched:?}"
        );

        tighten(&data).unwrap();
        private(&data.join("logs"));
        tighten_logs(&data.join("logs")).unwrap();
        for path in ["", "logs", "web", "web/cache", "secret"]
            .iter()
            .chain(&files)
        {
            private(&data.join(path));
        }
        assert!(sddl(&data).starts_with("D:P"), "还在继承上级");
        assert!(
            sddl(&data.join("web/cache/x")).contains(";AC)"),
            "浏览器的沙箱用不了缓存"
        );
        for (before, path) in &untouched {
            assert_eq!(&sddl(path), before, "动了 {}", path.display());
        }

        // 之后上级再开权限也传不进来，新建和替换的文件一样
        icacls(&temp, &["/grant", "*S-1-1-0:(OI)(CI)M"]);
        fs::write(data.join("profiles.json.tmp"), "新的").unwrap();
        fs::rename(data.join("profiles.json.tmp"), data.join("profiles.json")).unwrap();
        fs::create_dir_all(data.join("new/deep")).unwrap();
        fs::write(data.join("new/deep/x"), "").unwrap();
        for path in [
            "profiles.json",
            "new",
            "new/deep",
            "new/deep/x",
            "logs/mihomo.log",
        ] {
            private(&data.join(path));
        }

        // 单独给数据目录开了权限的，下次打开时去掉
        icacls(&data, &["/grant", &format!("*{USERS}:(OI)(CI)M")]);
        tighten(&data).unwrap();
        tighten_logs(&data.join("logs")).unwrap();
        for path in ["", "logs"].iter().chain(&files) {
            private(&data.join(path));
        }
        let before = sddl(&data);
        tighten(&data).unwrap();
        assert_eq!(sddl(&data), before);
        fs::remove_dir(data.join("link")).unwrap();
        fs::remove_dir_all(&temp).unwrap();
    }

    /// 别的账户读不到账号的登录。Codex 沙箱给命令用的、应用容器和虚拟机的权限还在
    #[test]
    fn other_accounts_cannot_read_the_logins() {
        const SANDBOX: &str = "S-1-5-21-1-2-3-4";
        const MACHINES: &str = "S-1-5-83-0";
        let root = std::env::temp_dir().join(format!("ioswitch-evict-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // 临时目录可能已经给过别的账户权限
        tighten(&root).unwrap();
        let account = root.join("01234567");
        let login = account.join(r".codex\auth.json");
        let project = account.join(r"Documents\proj");
        fs::create_dir_all(login.parent().unwrap()).unwrap();
        fs::create_dir_all(&project).unwrap();
        fs::write(&login, "x").unwrap();
        for sid in [SANDBOX, MACHINES, PACKAGES] {
            grant(&project, sid);
        }
        let all = [&root, &account, &login, &project];
        let shown = || all.map(|path| sddl(path));
        let before = shown();
        evict(&root);
        thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(shown(), before, "没有别的账户时动了");

        // 每台电脑都有来宾账户，编号的开头和本人一样
        let user = process::user_sid().unwrap();
        let guest = format!("{}-501", user.rsplit_once('-').unwrap().0);
        for sid in [&*guest, USERS] {
            icacls(&root, &["/grant", &format!("*{sid}:(OI)(CI)M")]);
        }
        let open = |text: &String| text.contains(";BU)") || text.contains(";LG)");
        assert!(shown().iter().all(open), "{:?}", shown());
        evict(&root);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while shown().iter().any(open) {
            assert!(std::time::Instant::now() < end, "{:?}", shown());
            thread::sleep(std::time::Duration::from_millis(100));
        }
        let left = sddl(&project);
        for sid in [SANDBOX, MACHINES, ";AC)"] {
            assert!(left.contains(sid), "{sid} 也去掉了：{left}");
        }
        assert_eq!(fs::read(&login).unwrap(), b"x");
        fs::remove_dir_all(root).unwrap();
    }
}
