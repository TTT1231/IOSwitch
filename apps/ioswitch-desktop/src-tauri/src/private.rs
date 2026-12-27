//! 数据目录里存着订阅地址和密钥，只留给当前用户和系统。上级目录可能给别的账户开过权限，
//! 例如 Codex 沙箱的用户组，所以数据目录不再继承它，里面已有的文件逐个去掉别的账户。

use std::{
    ffi::c_void,
    fs, io,
    mem::zeroed,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr,
};

use ioswitch_terminal::process;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION_DS, AddAce,
        Authorization::ConvertStringSidToSidW, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION,
        EqualSid, GetAce, GetKernelObjectSecurity, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetSidIdentifierAuthority,
        INHERIT_ONLY_ACE, InitializeAcl, InitializeSecurityDescriptor, OBJECT_INHERIT_ACE,
        OWNER_SECURITY_INFORMATION, PSID, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED,
        SE_DACL_PROTECTED, SECURITY_DESCRIPTOR, SetKernelObjectSecurity,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    },
    Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL,
        WRITE_DAC, WRITE_OWNER,
    },
};

/// 用户自己留的旧备份，权限也不动
const BACKUPS: [&str; 2] = ["before-accept-", "before-move-"];

const ALLOW: u8 = 0;
const DENY: u8 = 1;
/// 应用容器的 SID（S-1-15-…）。浏览器的沙箱进程靠它读写缓存，它不是另一个账户，
/// 用户本人进不去的地方它也进不去
const APP_PACKAGE: [u8; 6] = [0, 0, 0, 0, 0, 15];

/// 收紧数据目录和里面已有的文件，之后新建的自动继承。个别文件改不了不影响其余的，返回第一个错误
pub fn tighten(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let accounts = Accounts::new()?;
    // 先改目录再列出内容，中间新建的文件已经继承了新的权限
    accounts.fix(dir, true, true)?;
    let mut first = Ok(());
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let folder = entry.file_type()?.is_dir();
        if !(folder && BACKUPS.iter().any(|backup| name.starts_with(backup))) {
            accounts.walk(&entry.path(), folder, &mut first);
        }
    }
    first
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
    user: Sid,
    system: Sid,
    admins: Sid,
}

impl Accounts {
    fn new() -> io::Result<Self> {
        Ok(Self {
            user: Sid::new(&process::user_sid()?)?,
            system: Sid::new("S-1-5-18")?,
            admins: Sid::new("S-1-5-32-544")?,
        })
    }

    fn walk(&self, path: &Path, folder: bool, first: &mut io::Result<()>) {
        let mut note = |result: io::Result<()>| match result {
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

    /// 去掉别的账户的权限，其余的原样保留。`root` 是数据目录本身，不再继承上级
    fn fix(&self, path: &Path, folder: bool, root: bool) -> io::Result<()> {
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
                            user || self.system.is(sid)
                                || (*GetSidIdentifierAuthority(sid)).Value == APP_PACKAGE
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
            || ![&self.user, &self.system, &self.admins]
                .iter()
                .any(|known| known.is(owner));
        if !dropped && own && !stranger && (protected || !root) {
            return Ok(());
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
            done(SetKernelObjectSecurity(file.as_raw_handle(), parts, new))
        }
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
        for path in ["", "logs"].iter().chain(&files) {
            private(&data.join(path));
        }
        let before = sddl(&data);
        tighten(&data).unwrap();
        assert_eq!(sddl(&data), before);
        fs::remove_dir(data.join("link")).unwrap();
        fs::remove_dir_all(&temp).unwrap();
    }
}
