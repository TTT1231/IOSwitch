//! 日常浏览器的 Claude 域名拦截策略。不管日常浏览器走不走其他代理，访问 Claude 相关域名都会
//! 在发出请求前被浏览器直接拦下。
//!
//! Chrome 和 Edge 会被 IOSwitch 自己用来打开账号网页版，所以把它们的 `URLBlocklist` 子键权限
//! 收紧到只允许 `S-1-5-15`（This Organization）读取：日常浏览器启用着这个组，能读到黑名单并拦截；
//! IOSwitch 打开的受管浏览器把这个组设成了只用于拒绝，打开子键时返回拒绝访问，因此照常放行。
//! Firefox 和 Brave 不会被 IOSwitch 使用，直接拦截即可。
//!
//! 已有其他管理员或软件写好的策略一律保留不覆盖；关闭「Claude防护」或卸载时只删 IOSwitch 自己写的。

use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, ptr};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA,
        ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, LocalFree,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
            SDDL_REVISION_1,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    },
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, KEY_READ, KEY_WOW64_64KEY,
        KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW,
        RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegGetKeySecurity, RegOpenKeyExW,
        RegQueryValueExW, RegSetKeySecurity, RegSetValueExW,
    },
};

/// 全部 Claude / Anthropic 相关域名。Chromium `URLBlocklist` 写主机名同时覆盖裸域和全部子域；
/// Firefox `WebsiteFilter` 写成 `*://*.域名/*` 同样覆盖裸域和全部子域
pub const DOMAINS: [&str; 6] = [
    "claude.ai",
    "claude.com",
    "anthropic.com",
    "claudeusercontent.com",
    "clau.de",
    "anthropic.ai",
];

const POLICIES: &str = r"SOFTWARE\Policies";
const OWNER: &str = r"SOFTWARE\IOSwitch\ClaudeBrowserPolicy";
const OWNER_PARENT: &str = r"SOFTWARE\IOSwitch";

/// `DELETE | READ_CONTROL | WRITE_DAC`：不给管理员 `KEY_READ`，即使以管理员身份运行 IOSwitch，
/// 受管浏览器也读不到 `URLBlocklist`；同时提权卸载/关闭时仍可改回权限并删除。
/// `S-1-5-15` 保留 `KR`（含 `READ_CONTROL`），日常浏览器和未标记的 IOSwitch 都能读
const ISOLATED_SDDL: &str = "D:P(A;;KA;;;SY)(A;;0x00070000;;;BA)(A;;KR;;;S-1-5-15)";
const ADMIN_SDDL: &str = "D:P(A;;KA;;;SY)(A;;KA;;;BA)";
const MARK_SID: &str = "S-1-5-15";
const SYSTEM_SID: &str = "S-1-5-18";

const WRITE_DAC_ACCESS: u32 = 0x0004_0000 | 0x0002_0000;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const KEY_READ_BITS: u32 = 0x0001 | 0x0008 | 0x8000_0000 | 0x1000_0000;

struct Target {
    id: &'static str,
    /// 相对于策略根路径的键
    key: &'static str,
    /// 清理时向上尝试删除的空父键（绝不碰 `Microsoft` 等系统共用键）
    prune: &'static [&'static str],
    /// IOSwitch 会打开同款浏览器，需要用 `S-1-5-15` 权限隔离
    isolated: bool,
    firefox: bool,
}

const TARGETS: [Target; 4] = [
    Target {
        id: "chrome",
        key: r"Google\Chrome\URLBlocklist",
        prune: &[r"Google\Chrome", "Google"],
        isolated: true,
        firefox: false,
    },
    Target {
        id: "edge",
        key: r"Microsoft\Edge\URLBlocklist",
        prune: &[r"Microsoft\Edge"],
        isolated: true,
        firefox: false,
    },
    Target {
        id: "brave",
        key: r"BraveSoftware\Brave\URLBlocklist",
        prune: &[r"BraveSoftware\Brave", "BraveSoftware"],
        isolated: false,
        firefox: false,
    },
    Target {
        id: "firefox",
        key: r"Mozilla\Firefox\WebsiteFilter\Block",
        prune: &[
            r"Mozilla\Firefox\WebsiteFilter",
            r"Mozilla\Firefox",
            "Mozilla",
        ],
        isolated: false,
        firefox: true,
    },
];

impl Target {
    fn entries(&self) -> Vec<String> {
        if self.firefox {
            DOMAINS.iter().map(|d| format!("*://*.{d}/*")).collect()
        } else {
            DOMAINS.iter().map(|d| (*d).to_string()).collect()
        }
    }
}

/// 策略写在哪里。生产写在 `HKLM\SOFTWARE\Policies`，测试换到 `HKCU` 下的临时键
#[derive(Clone, Debug)]
pub struct Store {
    root: HKEY,
    policies: String,
    owner: String,
    owner_parent: String,
    /// `ISOLATED_SDDL` 是否在测试里加上当前用户只改权限（生产为 `ISOLATED_SDDL`）
    real: bool,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            root: HKEY_LOCAL_MACHINE,
            policies: POLICIES.into(),
            owner: OWNER.into(),
            owner_parent: OWNER_PARENT.into(),
            real: true,
        }
    }
}

impl Store {
    /// 放在 `HKCU\<base>` 下面，只用于测试
    pub fn testing(base: &str) -> Self {
        Self {
            root: HKEY_CURRENT_USER,
            policies: format!(r"{base}\Policies"),
            owner: format!(r"{base}\Owner\ClaudeBrowserPolicy"),
            owner_parent: format!(r"{base}\Owner"),
            real: false,
        }
    }

    fn target_path(&self, target: &Target) -> String {
        format!(r"{}\{}", self.policies, target.key)
    }

    fn prune_path(&self, rel: &str) -> String {
        format!(r"{}\{}", self.policies, rel)
    }

    fn isolated_sddl(&self) -> String {
        if self.real {
            ISOLATED_SDDL.into()
        } else {
            // 测试跑在普通用户的 HKCU 下，把当前用户也加进改权限/删除（不给读值）以便清理
            let user = crate::process::user_sid().unwrap_or_else(|_| "BA".into());
            format!(
                "D:P(A;;KA;;;SY)(A;;0x00070000;;;BA)(A;;0x00070000;;;{user})(A;;KR;;;{MARK_SID})"
            )
        }
    }

    fn unlock_sddl(&self) -> String {
        if self.real {
            ADMIN_SDDL.into()
        } else {
            let user = crate::process::user_sid().unwrap_or_else(|_| "BA".into());
            format!("D:P(A;;KA;;;SY)(A;;KA;;;BA)(A;;KA;;;{user})")
        }
    }

    /// 写入全部日常浏览器的拦截策略。已有其他管理员写过的键保留不动
    pub fn enable(&self) -> io::Result<()> {
        for target in &TARGETS {
            self.enable_one(target)?;
        }
        Ok(())
    }

    fn enable_one(&self, target: &Target) -> io::Result<()> {
        let path = self.target_path(target);
        let desired = target.entries();
        let owned = self.read_owner(target.id)?;
        let existed = self.key_exists(&path)?;

        if existed {
            let Some(recorded) = owned else {
                // 别人先写好的策略，不能覆盖
                return Ok(());
            };
            let prev_dacl = if target.isolated {
                let dacl = self.read_raw_dacl(&path).ok();
                self.set_sddl(&path, &self.unlock_sddl())?;
                dacl
            } else {
                None
            };
            let current = self.read_list(&path)?;
            if current != recorded {
                // 别人后来改过里面的内容，不再接管，还原原权限并去掉归属标记
                if let Some(dacl) = prev_dacl {
                    let _ = self.set_raw_dacl(&path, &dacl);
                }
                let _ = self.write_owner(target.id, None);
                return Ok(());
            }
            self.sync_list(&path, &desired)?;
        } else {
            self.create_key(&path)?;
            self.sync_list(&path, &desired)?;
        }

        if target.isolated {
            self.set_sddl(&path, &self.isolated_sddl())?;
        }
        self.write_owner(target.id, Some(&desired))
    }

    /// 删除 IOSwitch 自己写的浏览器拦截策略，别人的和被改过的都留着
    pub fn disable(&self) -> io::Result<()> {
        for target in &TARGETS {
            self.disable_one(target)?;
        }
        let _ = self.delete_empty_key(&self.owner);
        let _ = self.delete_empty_key(&self.owner_parent);
        Ok(())
    }

    fn disable_one(&self, target: &Target) -> io::Result<()> {
        let Some(recorded) = self.read_owner(target.id)? else {
            return Ok(());
        };
        let path = self.target_path(target);
        if self.key_exists(&path)? {
            let prev_dacl = if target.isolated {
                let dacl = self.read_raw_dacl(&path).ok();
                self.set_sddl(&path, &self.unlock_sddl())?;
                dacl
            } else {
                None
            };
            let current = self.read_list(&path)?;
            if current == recorded {
                self.delete_leaf_key(&path)?;
                for parent in target.prune {
                    let _ = self.delete_empty_key(&self.prune_path(parent));
                }
            } else if let Some(dacl) = prev_dacl {
                let _ = self.set_raw_dacl(&path, &dacl);
            }
        }
        self.write_owner(target.id, None)
    }

    /// 所有日常浏览器的策略都在位：要么是本版 IOSwitch 写的且隔离权限完好，要么本来就被别人占用。
    /// 普通权限即可查询（IOSwitch 主进程启用着 `S-1-5-15`）
    pub fn ready(&self) -> io::Result<bool> {
        for target in &TARGETS {
            if !self.target_ready(target)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn target_ready(&self, target: &Target) -> io::Result<bool> {
        let path = self.target_path(target);
        let owned = self.read_owner(target.id)?;
        let Some(key) = self.open_key(&path, KEY_READ)? else {
            return Ok(false);
        };
        let Some(_) = owned else {
            // 别人占用的键存在就算就绪，不反复弹管理员确认去抢
            return Ok(true);
        };
        let values = read_numbered_values(key.0)?;
        if values != target.entries() {
            return Ok(false);
        }
        if target.isolated && !is_isolated_dacl(key.0)? {
            return Ok(false);
        }
        Ok(true)
    }

    /// 有任意一条由 IOSwitch 登记的浏览器策略（卸载时判断是否需要提权清理）
    pub fn present(&self) -> bool {
        TARGETS
            .iter()
            .any(|target| self.read_owner(target.id).ok().flatten().is_some())
    }

    fn key_exists(&self, path: &str) -> io::Result<bool> {
        let mut handle = ptr::null_mut();
        // SAFETY: 路径以 0 结尾，输出指针有效；只用 READ_CONTROL 判断键是否存在（管理员对隔离键也有它）
        let code = unsafe {
            RegOpenKeyExW(
                self.root,
                wide(path).as_ptr(),
                0,
                0x0002_0000 | KEY_WOW64_64KEY,
                &mut handle,
            )
        };
        match code {
            0 => {
                // SAFETY: 刚打开的句柄只关闭一次
                unsafe { RegCloseKey(handle) };
                Ok(true)
            }
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
            ERROR_ACCESS_DENIED => Ok(true),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn open_key(&self, path: &str, access: u32) -> io::Result<Option<RegKey>> {
        let mut handle = ptr::null_mut();
        // SAFETY: 路径以 0 结尾，输出指针有效
        let code = unsafe {
            RegOpenKeyExW(
                self.root,
                wide(path).as_ptr(),
                0,
                access | KEY_WOW64_64KEY,
                &mut handle,
            )
        };
        match code {
            0 => Ok(Some(RegKey(handle))),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn create_key(&self, path: &str) -> io::Result<RegKey> {
        let mut handle = ptr::null_mut();
        // SAFETY: 路径以 0 结尾，输出指针有效
        let code = unsafe {
            RegCreateKeyExW(
                self.root,
                wide(path).as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS | KEY_WOW64_64KEY,
                ptr::null(),
                &mut handle,
                ptr::null_mut(),
            )
        };
        check(code)?;
        Ok(RegKey(handle))
    }

    fn read_list(&self, path: &str) -> io::Result<Vec<String>> {
        let Some(key) = self.open_key(path, KEY_READ)? else {
            return Ok(vec![]);
        };
        read_numbered_values(key.0)
    }

    fn sync_list(&self, path: &str, entries: &[String]) -> io::Result<()> {
        let key = self.create_key(path)?;
        // 清掉旧版本留下的值，再按 1..=N 写入
        for name in enum_value_names(key.0)? {
            // SAFETY: 句柄有效，值名以 0 结尾
            let code = unsafe { RegDeleteValueW(key.0, wide(&name).as_ptr()) };
            if code != 0 && code != ERROR_FILE_NOT_FOUND {
                check(code)?;
            }
        }
        for (index, entry) in entries.iter().enumerate() {
            let name = wide(&(index + 1).to_string());
            let data = wide(entry);
            // SAFETY: 句柄有效，数据长度按字节如实传入
            check(unsafe {
                RegSetValueExW(
                    key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            })?;
        }
        Ok(())
    }

    fn delete_leaf_key(&self, path: &str) -> io::Result<()> {
        // 策略键下理论上没有子键，仍只删没有子键的叶键，避免误删别的数据
        let Some(key) = self.open_key(path, KEY_READ)? else {
            return Ok(());
        };
        let has_subkeys = !enum_subkey_names(key.0)?.is_empty();
        drop(key);
        if has_subkeys {
            return Ok(());
        }
        // SAFETY: 路径以 0 结尾
        let code = unsafe { RegDeleteKeyW(self.root, wide(path).as_ptr()) };
        match code {
            0 | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn delete_empty_key(&self, path: &str) -> io::Result<()> {
        let Some(key) = self.open_key(path, KEY_READ)? else {
            return Ok(());
        };
        let empty = enum_value_names(key.0)?.is_empty() && enum_subkey_names(key.0)?.is_empty();
        drop(key);
        if !empty {
            return Ok(());
        }
        // SAFETY: 路径以 0 结尾
        let code = unsafe { RegDeleteKeyW(self.root, wide(path).as_ptr()) };
        match code {
            0 | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DIR_NOT_EMPTY => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn read_owner(&self, id: &str) -> io::Result<Option<Vec<String>>> {
        let Some(key) = self.open_key(&self.owner, KEY_READ)? else {
            return Ok(None);
        };
        let Some(text) = read_sz(key.0, id)? else {
            return Ok(None);
        };
        Ok(Some(
            text.lines()
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
        ))
    }

    fn write_owner(&self, id: &str, entries: Option<&[String]>) -> io::Result<()> {
        match entries {
            Some(entries) => {
                let key = self.create_key(&self.owner)?;
                let data = wide(&entries.join("\n"));
                // SAFETY: 句柄有效，长度按字节如实传入
                check(unsafe {
                    RegSetValueExW(
                        key.0,
                        wide(id).as_ptr(),
                        0,
                        REG_SZ,
                        data.as_ptr().cast(),
                        (data.len() * 2) as u32,
                    )
                })
            }
            None => {
                let Some(key) = self.open_key(&self.owner, KEY_WRITE)? else {
                    return Ok(());
                };
                // SAFETY: 句柄有效，值名以 0 结尾
                let code = unsafe { RegDeleteValueW(key.0, wide(id).as_ptr()) };
                match code {
                    0 | ERROR_FILE_NOT_FOUND => Ok(()),
                    code => Err(io::Error::from_raw_os_error(code as i32)),
                }
            }
        }
    }

    fn set_sddl(&self, path: &str, sddl: &str) -> io::Result<()> {
        let key = self
            .open_key(path, WRITE_DAC_ACCESS)?
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32))?;
        let sd = descriptor(sddl)?;
        // SAFETY: 句柄和安全描述符在调用期间有效
        check(unsafe {
            RegSetKeySecurity(
                key.0,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                sd.0,
            )
        })
    }

    fn read_raw_dacl(&self, path: &str) -> io::Result<Vec<u8>> {
        let key = self
            .open_key(path, 0x0002_0000)?
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32))?;
        read_security_descriptor(key.0)
    }

    fn set_raw_dacl(&self, path: &str, raw: &[u8]) -> io::Result<()> {
        let key = self
            .open_key(path, WRITE_DAC_ACCESS)?
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32))?;
        // SAFETY: `raw` 是此前由 RegGetKeySecurity 读出的有效安全描述符缓冲区
        check(unsafe {
            RegSetKeySecurity(
                key.0,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                raw.as_ptr().cast_mut().cast(),
            )
        })
    }
}

/// 打开并启用全部日常浏览器拦截策略（需要管理员权限）
pub fn enable() -> io::Result<()> {
    Store::default().enable()
}

/// 关闭并清理 IOSwitch 自己写的浏览器拦截策略（需要管理员权限）
pub fn disable() -> io::Result<()> {
    Store::default().disable()
}

/// 日常浏览器拦截策略是否都在位（普通权限可查）
pub fn ready() -> io::Result<bool> {
    Store::default().ready()
}

/// 是否存在 IOSwitch 登记过的浏览器拦截策略（普通权限可查）
pub fn present() -> bool {
    Store::default().present()
}

// ---- Win32 注册表与安全描述符辅助 ----

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: 句柄由 RegOpenKeyExW / RegCreateKeyExW 打开，只关闭一次
        unsafe { RegCloseKey(self.0) };
    }
}

struct Local(*mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: 由系统转换函数分配，只释放一次
        unsafe { LocalFree(self.0) };
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

fn check(code: u32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn descriptor(sddl: &str) -> io::Result<Local> {
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let mut size = 0;
    // SAFETY: SDDL 以 0 结尾，输出指针有效
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(sd))
}

fn sid(text: &str) -> io::Result<Local> {
    let mut found = ptr::null_mut();
    // SAFETY: SID 字符串以 0 结尾，输出指针有效
    if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut found) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(found))
}

fn enum_value_names(key: HKEY) -> io::Result<Vec<String>> {
    let mut out = vec![];
    let mut name = vec![0u16; 256];
    let mut index = 0u32;
    loop {
        let mut len = name.len() as u32;
        // SAFETY: 句柄有效，缓冲区长度如实传入
        let code = unsafe {
            RegEnumValueW(
                key,
                index,
                name.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        match code {
            0 => {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
                index += 1;
            }
            ERROR_MORE_DATA => name.resize(name.len() * 2, 0),
            ERROR_NO_MORE_ITEMS => return Ok(out),
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

fn enum_subkey_names(key: HKEY) -> io::Result<Vec<String>> {
    let mut out = vec![];
    let mut name = vec![0u16; 256];
    let mut index = 0u32;
    loop {
        let mut len = name.len() as u32;
        // SAFETY: 句柄有效，缓冲区长度如实传入
        let code = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        match code {
            0 => {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
                index += 1;
            }
            ERROR_MORE_DATA => name.resize(name.len() * 2, 0),
            ERROR_NO_MORE_ITEMS => return Ok(out),
            code => return Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

fn read_sz(key: HKEY, name: &str) -> io::Result<Option<String>> {
    let name = wide(name);
    let mut kind = 0u32;
    let mut size = 0u32;
    // SAFETY: 句柄和值名有效，先查询长度
    let code = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            ptr::null(),
            &mut kind,
            ptr::null_mut(),
            &mut size,
        )
    };
    match code {
        0 => {}
        ERROR_FILE_NOT_FOUND => return Ok(None),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    if kind != REG_SZ {
        return Ok(None);
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: 缓冲区按字节长度如实传入
    check(unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            ptr::null(),
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    })?;
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Ok(Some(String::from_utf16_lossy(&buf[..len])))
}

/// 读出按数字顺序 `1..=N` 存的策略列表；如果有非数字值名或不是 `REG_SZ`，照原样拼入以便识别改动
fn read_numbered_values(key: HKEY) -> io::Result<Vec<String>> {
    let mut names = enum_value_names(key)?;
    names.sort_by_key(|name| {
        (
            name.parse::<u32>().is_err(),
            name.parse::<u32>().ok(),
            name.clone(),
        )
    });
    let mut values = Vec::with_capacity(names.len());
    for (at, name) in names.iter().enumerate() {
        let numbered = name.parse::<usize>().ok() == Some(at + 1);
        match read_sz(key, name)? {
            Some(val) if numbered => values.push(val),
            Some(val) => values.push(format!("{name}={val}")),
            None => values.push(format!("{name}=<non-sz>")),
        }
    }
    Ok(values)
}

fn read_security_descriptor(key: HKEY) -> io::Result<Vec<u8>> {
    let mut size = 0u32;
    // SAFETY: 第一次查询所需缓冲区大小
    let code =
        unsafe { RegGetKeySecurity(key, DACL_SECURITY_INFORMATION, ptr::null_mut(), &mut size) };
    if code != 0 && code != 122
    /* ERROR_INSUFFICIENT_BUFFER */
    {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let mut buf = vec![0u8; size.max(1) as usize];
    // SAFETY: 缓冲区大小如实传入
    check(unsafe {
        RegGetKeySecurity(
            key,
            DACL_SECURITY_INFORMATION,
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    })?;
    buf.truncate(size as usize);
    Ok(buf)
}

/// 检查隔离键的 DACL：必须阻断继承，且除了 `SYSTEM` 和 `S-1-5-15` 以外，没有其他主体拥有读值权限
fn is_isolated_dacl(key: HKEY) -> io::Result<bool> {
    let raw = read_security_descriptor(key)?;
    let sd: PSECURITY_DESCRIPTOR = raw.as_ptr().cast_mut().cast();
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `sd` 是 RegGetKeySecurity 返回的有效安全描述符
    if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if control & SE_DACL_PROTECTED as u16 == 0 {
        return Ok(false);
    }
    let mut present = 0i32;
    let mut defaulted = 0i32;
    let mut dacl: *mut ACL = ptr::null_mut();
    // SAFETY: `sd` 有效，输出指针有效
    if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if present == 0 || dacl.is_null() {
        return Ok(false);
    }
    let mut info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `dacl` 指向 `raw` 内有效的 ACL
    if unsafe {
        GetAclInformation(
            dacl,
            (&raw mut info).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mark = sid(MARK_SID)?;
    let system = sid(SYSTEM_SID)?;
    let mut saw_mark_read = false;
    for index in 0..info.AceCount {
        let mut ace_ptr: *mut core::ffi::c_void = ptr::null_mut();
        // SAFETY: `index < info.AceCount`
        if unsafe { GetAce(dacl, index, &mut ace_ptr) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `ace_ptr` 指向有效 ACE
        let header = unsafe { &*(ace_ptr as *const ACE_HEADER) };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            continue;
        }
        // SAFETY: `AceType == ACCESS_ALLOWED_ACE_TYPE`
        let allowed = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
        let reads = allowed.Mask & KEY_READ_BITS != 0;
        if !reads {
            continue;
        }
        let ace_sid = (&raw const allowed.SidStart).cast_mut().cast();
        // SAFETY: 两个 SID 指针均有效
        let is_mark = unsafe { EqualSid(ace_sid, mark.0) != 0 };
        let is_system = unsafe { EqualSid(ace_sid, system.0) != 0 };
        if is_mark {
            saw_mark_read = true;
        } else if !is_system {
            return Ok(false);
        }
    }
    Ok(saw_mark_read)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    struct Area {
        base: String,
        store: Store,
    }

    impl Area {
        fn new(name: &str) -> Self {
            let base = format!(
                r"Software\IOSwitch-test-claude-policy-{}-{name}",
                std::process::id()
            );
            let store = Store::testing(&base);
            Self { base, store }
        }

        fn reg(&self, args: &[&str]) {
            let done = Command::new("reg.exe").args(args).output().unwrap();
            assert!(done.status.success(), "{args:?} -> {done:?}");
        }
    }

    impl Drop for Area {
        fn drop(&mut self) {
            let _ = self.store.disable();
            let _ = Command::new("reg.exe")
                .args(["delete", &format!(r"HKCU\{}", self.base), "/f"])
                .output();
        }
    }

    #[test]
    fn enables_checks_and_cleans_up_all_browsers() {
        let area = Area::new("lifecycle");
        let marked = crate::fence::marked(&crate::process::Process::current()).unwrap_or(false);
        assert!(!area.store.present());
        assert!(!area.store.ready().unwrap());

        area.store.enable().unwrap();
        assert!(area.store.present());

        if !marked {
            assert!(area.store.ready().unwrap());
            for target in &TARGETS {
                let path = area.store.target_path(target);
                let values = area.store.read_list(&path).unwrap();
                assert_eq!(values, target.entries(), "{}", target.id);
                if target.isolated {
                    let key = area.store.open_key(&path, KEY_READ).unwrap().unwrap();
                    assert!(is_isolated_dacl(key.0).unwrap(), "{}", target.id);
                }
            }
        } else {
            // 运行在带 IOSwitch 标记的进程里时，受隔离的 Chrome/Edge 子键会被拒绝读取，
            // 未隔离的 Brave/Firefox 仍可读
            for target in &TARGETS {
                let path = area.store.target_path(target);
                let opened = area.store.open_key(&path, KEY_READ);
                if target.isolated {
                    assert_eq!(
                        opened.err().and_then(|e| e.raw_os_error()),
                        Some(ERROR_ACCESS_DENIED as i32),
                        "{} 应对受管进程拒绝访问",
                        target.id
                    );
                } else {
                    let key = opened.unwrap().unwrap();
                    assert_eq!(read_numbered_values(key.0).unwrap(), target.entries());
                }
            }
        }

        // 幂等重装
        area.store.enable().unwrap();
        // 关闭后清理干净，不留空键
        area.store.disable().unwrap();
        assert!(!area.store.present());
        assert!(!area.store.ready().unwrap());
        for target in &TARGETS {
            assert!(
                !area
                    .store
                    .key_exists(&area.store.target_path(target))
                    .unwrap(),
                "{} 未清理",
                target.id
            );
        }
    }

    #[test]
    fn keeps_preexisting_policies_written_by_others() {
        let area = Area::new("foreign");
        let chrome = format!(r"HKCU\{}\Policies\Google\Chrome\URLBlocklist", area.base);
        area.reg(&[
            "add",
            &chrome,
            "/v",
            "1",
            "/t",
            "REG_SZ",
            "/d",
            "other.test",
            "/f",
        ]);

        area.store.enable().unwrap();
        // 不覆盖别人写好的 Chrome URLBlocklist
        let values = area
            .store
            .read_list(&area.store.target_path(&TARGETS[0]))
            .unwrap();
        assert_eq!(values, ["other.test"]);

        // 卸载/关闭也不删别人的，只删 IOSwitch 自己写的其他浏览器策略
        area.store.disable().unwrap();
        let values = area
            .store
            .read_list(&area.store.target_path(&TARGETS[0]))
            .unwrap();
        assert_eq!(values, ["other.test"]);
        assert!(
            !area
                .store
                .key_exists(&area.store.target_path(&TARGETS[1]))
                .unwrap()
        );
    }

    #[test]
    fn keeps_policy_if_someone_else_modified_it_later() {
        let area = Area::new("modified");
        area.store.enable().unwrap();

        // 模拟管理员后来改动了 Brave 的 URLBlocklist
        let brave = format!(
            r"HKCU\{}\Policies\BraveSoftware\Brave\URLBlocklist",
            area.base
        );
        area.reg(&[
            "add",
            &brave,
            "/v",
            "99",
            "/t",
            "REG_SZ",
            "/d",
            "custom.test",
            "/f",
        ]);

        area.store.disable().unwrap();
        let values = area
            .store
            .read_list(&area.store.target_path(&TARGETS[2]))
            .unwrap();
        assert!(values.iter().any(|v| v.contains("custom.test")));
    }

    #[test]
    fn marked_child_process_cannot_read_isolated_chrome_or_edge_policy() {
        let area = Area::new("child");
        area.store.enable().unwrap();
        let reg = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()),
        )
        .join(r"System32\reg.exe");
        let env: Vec<_> = std::env::vars_os().collect();
        for target in TARGETS.iter().filter(|t| t.isolated) {
            let full = format!(r"HKCU\{}", area.store.target_path(target));
            let args = ["query".into(), full.into()];
            let mut child = crate::process::spawn_detached(&reg, &args, &env).unwrap();
            child.resume().unwrap();
            let code = child
                .process
                .wait(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            assert_ne!(code, Some(0), "带标记子进程不该读到 {}", target.id);
        }
    }

    #[test]
    fn tampered_acl_on_isolated_policy_is_detected() {
        let area = Area::new("acl");
        area.store.enable().unwrap();
        let chrome = area.store.target_path(&TARGETS[0]);
        // 放宽权限后，即使内容未变也必须被识别为隔离失效
        area.store
            .set_sddl(&chrome, &area.store.unlock_sddl())
            .unwrap();
        let key = area.store.open_key(&chrome, KEY_READ).unwrap().unwrap();
        assert!(!is_isolated_dacl(key.0).unwrap());
        assert!(!area.store.ready().unwrap());
    }
}
