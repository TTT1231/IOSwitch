//! 断网保护：IOSwitch 打开的终端和浏览器带一个标记，Windows 筛选平台（WFP）里的规则
//! 按标记拦下直连外网的。规则装一次长期有效，要管理员；打标记、查规则和试连都不用。
//!
//! 标记是把令牌里的一个组设成「只用于拒绝」，子进程自动继承，自己去不掉。
//!
//! 另有一组不看标记的规则（Claude防护），拦下整台电脑直连 Claude 的、不经 IOSwitch 启动的
//! Claude 程序（连本机代理端口也拦），并配合日常浏览器策略拦下不经 IOSwitch 打开的 Claude 网页。

use std::{
    io,
    mem::zeroed,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr,
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, FWP_E_FILTER_NOT_FOUND, FWP_E_PROVIDER_NOT_FOUND,
            FWP_E_SUBLAYER_NOT_FOUND, HANDLE, LocalFree,
        },
        NetworkManagement::WindowsFilteringPlatform::{
            FWP_ACTION_BLOCK, FWP_ACTION_PERMIT, FWP_BYTE_BLOB, FWP_BYTE_BLOB_TYPE,
            FWP_CONDITION_FLAG_IS_LOOPBACK, FWP_MATCH_EQUAL, FWP_MATCH_FLAGS_ALL_SET,
            FWP_MATCH_FLAGS_NONE_SET, FWP_MATCH_PREFIX, FWP_SECURITY_DESCRIPTOR_TYPE, FWP_UINT8,
            FWP_UINT16, FWP_UINT32, FWP_V4_ADDR_AND_MASK, FWP_V4_ADDR_MASK, FWP_V6_ADDR_AND_MASK,
            FWP_V6_ADDR_MASK, FWPM_CONDITION_ALE_APP_ID, FWPM_CONDITION_ALE_USER_ID,
            FWPM_CONDITION_FLAGS, FWPM_CONDITION_IP_REMOTE_ADDRESS, FWPM_CONDITION_IP_REMOTE_PORT,
            FWPM_FILTER_CONDITION0, FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT, FWPM_FILTER_FLAG_DISABLED,
            FWPM_FILTER_FLAG_PERSISTENT, FWPM_FILTER0, FWPM_LAYER_ALE_AUTH_CONNECT_V4,
            FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_PROVIDER_FLAG_PERSISTENT, FWPM_PROVIDER0,
            FWPM_SESSION0, FWPM_SUBLAYER_FLAG_PERSISTENT, FWPM_SUBLAYER0, FwpmEngineClose0,
            FwpmEngineOpen0, FwpmFilterAdd0, FwpmFilterCreateEnumHandle0, FwpmFilterDeleteByKey0,
            FwpmFilterDestroyEnumHandle0, FwpmFilterEnum0, FwpmFilterGetById0, FwpmFilterGetByKey0,
            FwpmFreeMemory0, FwpmProviderAdd0, FwpmProviderDeleteByKey0, FwpmSubLayerAdd0,
            FwpmSubLayerDeleteByKey0, FwpmSubLayerGetByKey0, FwpmTransactionAbort0,
            FwpmTransactionBegin0, FwpmTransactionCommit0,
        },
        Networking::WinSock::{
            WSAEACCES, WSAEADDRNOTAVAIL, WSAEAFNOSUPPORT, WSAEHOSTUNREACH, WSAENETDOWN,
            WSAENETUNREACH,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
                SDDL_REVISION_1,
            },
            CreateRestrictedToken, EqualSid, GetTokenInformation, PSECURITY_DESCRIPTOR,
            SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
            TOKEN_GROUPS, TOKEN_QUERY, TokenGroups,
        },
        System::{
            Rpc::RPC_C_AUTHN_WINNT,
            SystemServices::{SE_GROUP_ENABLED, SE_GROUP_USE_FOR_DENY_ONLY},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
    core::GUID,
};

use crate::{
    claude_policy,
    collector::{self, Guard},
    lan::Net,
    process::{self, Process, Refused},
};

/// 当标记的组：This Organization。常见的登录方式都有它，几乎没有程序拿它授权
const MARK: &str = "S-1-5-15";
/// 日常浏览器的沙箱进程把所有组都设成只用于拒绝。这个组还启用着的，才是我们标记的
const LOCAL: &str = "S-1-2-0";
/// 所有应用容器，普通的和更严的。容器里的程序除了组还要写明容器，不然哪条规则都对不上，就放过去了。
/// Edge 和 Chrome 能在线给用户打开一项功能，把负责联网的进程放进容器
const CONTAINERS: &str = "(A;;CC;;;S-1-15-2-1)(A;;CC;;;S-1-15-2-2)";
const FENCE: Group = Group {
    name: "IOSwitch",
    provider: GUID::from_u128(0x5b0c3f1e_8a57_4c1d_9f42_7d1be0c65a10),
    sublayer: GUID::from_u128(0x5b0c3f1e_8a57_4c1d_9f42_7d1be0c65a11),
};
const CLAUDE: Group = Group {
    name: "IOSwitch Claude 防护",
    provider: GUID::from_u128(0x5b0c3f1e_8a57_4c1d_9f42_7d1be0c65a20),
    sublayer: GUID::from_u128(0x5b0c3f1e_8a57_4c1d_9f42_7d1be0c65a21),
};
/// 空的一组，只表示用户关掉了 [`CLAUDE`]。更新时看到它就不再装上
const CLAUDE_OFF: Group = Group {
    name: "IOSwitch 关闭 Claude 防护",
    provider: GUID::from_u128(0x5b0c3f1e_8a57_4c1d_9f42_7d1be0c65a30),
    sublayer: GUID::from_u128(0x5b0c3f1e_8a57_4c1d_9f42_7d1be0c65a31),
};
/// 用户信任的设备各有一条，和断网保护放在一组。重装断网保护时按名字认出来留着
const TRUSTED: &str = "IOSwitch 信任的设备";
/// 管理员和系统可以改，登录的用户只能读，用来查规则还在不在
const ACCESS: &str = "O:BAG:BAD:(A;;0xf07ff;;;BA)(A;;0xf07ff;;;SY)(A;;0x20080;;;AU)";

/// 试连的目标是文档专用的地址，不通向任何机器
pub(crate) const OUTSIDE: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
    IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
];
/// 拦住时立即报错，等到这么久就是没拦住
const ATTEMPT: Duration = Duration::from_millis(800);
/// 试连的程序从启动到退出。机器忙时启动本身就要一两秒
const PROBE: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// 开着的时候隔多久真的试连一次
const PROBE_EVERY: Duration = Duration::from_secs(5 * 60);
/// 试连没做完时隔多久再试
const PROBE_RETRY: Duration = Duration::from_secs(60);

/// 内部入口：`ioswitch __fence install|probe|claude|trust|distrust`
pub const COMMAND: &str = "__fence";

#[derive(Debug)]
pub enum Problem {
    /// 规则没装，或者是别的版本装的
    Missing,
    /// 规则在，但带标记的程序仍能直连
    Open,
    /// 查不了规则
    Failed(io::Error),
    /// 试连的程序没跑起来或没跑完，例如机器太忙。不知道拦没拦住
    Unfinished,
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Self::Missing => "还没有安装断网保护，请在 IOSwitch 里打开终端，按提示授权安装".into(),
            Self::Open => "断网保护没有生效，可能被其他安全软件影响".into(),
            Self::Failed(error) => format!("断网保护检查失败：{error}"),
            Self::Unfinished => "断网保护没有检查完，请重试".into(),
        }
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

// ---- 规则 ----

/// 一起装、一起删的规则
struct Group {
    name: &'static str,
    provider: GUID,
    sublayer: GUID,
}

#[derive(Debug)]
enum When {
    /// 令牌通过这份访问控制
    User(String),
    Loopback,
    NotLoopback,
    /// 程序的完整路径以它结尾，要小写
    Program(&'static str),
    Port(u16),
    V4(Ipv4Addr, u32),
    V6(Ipv6Addr, u8),
}

/// 同一层里从权重高的开始比，第一条符合的说了算。同一种条件写多个是「或」
#[derive(Debug)]
struct Rule {
    name: &'static str,
    v6: bool,
    weight: u8,
    block: bool,
    when: Vec<When>,
}

impl Rule {
    /// 编号由内容算出。改了规则编号就变，旧的认不出来，会请用户重新授权
    fn key(&self) -> GUID {
        let mut hash = 0x6c62272e07bb014262b821756295c58d_u128;
        for byte in format!("{self:?}").bytes() {
            hash = (hash ^ u128::from(byte)).wrapping_mul(0x0000000001000000000000000000013b);
        }
        GUID::from_u128(hash)
    }

    /// 拦下的算哪一类。放行的没有
    fn guard(&self) -> Option<Guard> {
        if !self.block {
            return None;
        }
        Some(match self.name {
            "IOSwitch 外网和局域网" => Guard::Direct,
            "IOSwitch 局域网里的 DNS" => Guard::LanDns,
            "IOSwitch 桌面应用的 SSH" => Guard::AppSsh,
            "IOSwitch Cowork 服务直连" => Guard::Cowork,
            _ if self.when.iter().any(|it| matches!(it, When::Program(_))) => Guard::ClaudeProgram,
            _ => Guard::ClaudeAddress,
        })
    }
}

fn rules() -> Vec<Rule> {
    let user = |aces: &str| When::User(format!("O:SYG:SYD:{aces}{CONTAINERS}"));
    let ours = || user(&format!("(A;;CC;;;{LOCAL})"));
    let rule = |name, v6, weight, block, when| Rule {
        name,
        v6,
        weight,
        block,
        when,
    };
    let mut all: Vec<_> = [false, true]
        .into_iter()
        .flat_map(|v6| {
            [
                // 组还启用着，或者根本没有这个组，都不是我们打开的
                rule(
                    "IOSwitch 其他程序",
                    v6,
                    15,
                    false,
                    vec![user(&format!("(A;;CC;;;{MARK})"))],
                ),
                rule(
                    "IOSwitch 系统程序",
                    v6,
                    14,
                    false,
                    vec![user(&format!("(D;;CC;;;{MARK})(A;;CC;;;WD)"))],
                ),
                rule("IOSwitch 本机", v6, 12, false, vec![When::Loopback]),
                rule("IOSwitch 外网和局域网", v6, 1, true, vec![ours()]),
            ]
        })
        .collect();
    // 下面两条管的是信任的设备，权重比 `trust` 高。没信任的本来就拦着
    all.extend([
        // 路由器会把域名查询转到外网
        rule(
            "IOSwitch 局域网里的 DNS",
            false,
            11,
            true,
            vec![ours(), When::Port(53), When::Port(853)],
        ),
        // 桌面应用自带的 SSH 会把 AI 放到对面跑，见 `remote`。SSH 只能经 `cli/ssh` 连，由它看是谁启动的。
        // 应用的主程序也拦，以后换成自己连的也过不去。Claude 桌面应用的由下面的 `claude_own_programs` 拦
        rule(
            "IOSwitch 桌面应用的 SSH",
            false,
            11,
            true,
            vec![
                ours(),
                When::Program(r"\ssh.exe"),
                When::Program(r"\chatgpt.exe"),
                When::Program(r"\antigravity.exe"),
            ],
        ),
    ]);
    all
}

fn trust(net: Net) -> Rule {
    Rule {
        name: TRUSTED,
        v6: false,
        weight: 10,
        block: false,
        when: vec![When::V4(net.ip, net.prefix.into())],
    }
}

/// Claude 的服务器地址，不管哪个程序、什么协议。来自官方公布的 Inbound IP addresses：
/// <https://platform.claude.com/docs/en/api/ip-addresses>。
/// 下载和静态文件用的是 Google 的公用地址，拦了会误伤别的网站
fn claude_rules() -> Vec<Rule> {
    let user = |aces: &str| When::User(format!("O:SYG:SYD:{aces}{CONTAINERS}"));
    let ours = || user(&format!("(A;;CC;;;{LOCAL})"));
    let rule = |name, v6, weight, block, when| Rule {
        name,
        v6,
        weight,
        block,
        when,
    };
    let mut all = vec![
        rule(
            CLAUDE.name,
            false,
            1,
            true,
            vec![
                When::V4(Ipv4Addr::new(160, 79, 104, 0), 23),
                When::V4(Ipv4Addr::new(153, 61, 224, 0), 22),
            ],
        ),
        rule(
            CLAUDE.name,
            true,
            1,
            true,
            vec![When::V6(
                Ipv6Addr::new(0x2607, 0x6bc0, 0, 0, 0, 0, 0, 0),
                48,
            )],
        ),
    ];
    for v6 in [false, true] {
        // 不是从 IOSwitch 启动的 claude.exe 和 update.exe，连本机回环代理端口也一起拦，
        // 防止走 Clash 等其他本机代理绕过 IOSwitch
        let mut unmarked = vec![user(&format!("(A;;CC;;;{MARK})"))];
        unmarked.extend(claude_own_programs());
        let mut system = vec![user(&format!("(D;;CC;;;{MARK})(A;;CC;;;WD)"))];
        system.extend(claude_own_programs());
        // 只有带 IOSwitch 标记的才放行本机回环（连档案代理、内部 IPC 和本地 MCP）
        let mut managed_local = vec![When::Loopback, ours()];
        managed_local.extend(claude_own_programs());
        all.extend([
            rule("IOSwitch 外部 Claude 程序", v6, 15, true, unmarked),
            rule("IOSwitch 系统 Claude 程序", v6, 14, true, system),
            rule("IOSwitch 受管 Claude 本机", v6, 12, false, managed_local),
            // 兜底：受管 Claude 的非回环（含局域网）以及无组沙箱进程一律拦截
            rule(CLAUDE.name, v6, 1, true, claude_own_programs()),
            // Cowork 的后台服务是系统服务，不带 IOSwitch 标记，受管桌面端要靠它连本机档案代理，
            // 所以只拦非回环
            rule(
                "IOSwitch Cowork 服务直连",
                v6,
                1,
                true,
                vec![When::Program(r"\cowork-svc.exe"), When::NotLoopback],
            ),
        ]);
    }
    all
}

/// Claude 自己的程序。桌面应用、官方命令装的 Claude Code、npm 装的和 VS Code
/// 扩展里带的都叫 claude.exe，更新后位置会变，名字不变。不看安装包身份：它启动的 git、npm
/// 和点链接打开的浏览器都会继承
fn claude_own_programs() -> Vec<When> {
    vec![
        When::Program(r"\claude.exe"),
        // exe 安装的桌面应用由它下载更新
        When::Program(r"\anthropicclaude\update.exe"),
    ]
}

// ---- WFP ----

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(crate) fn check(code: u32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

/// 由文字转换出来、要用 `LocalFree` 释放的内存
pub(crate) struct Local(pub *mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: 由系统的转换函数分配，只释放一次
        unsafe { LocalFree(self.0) };
    }
}

pub(crate) fn descriptor(text: &str) -> io::Result<(Local, u32)> {
    let mut found: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let mut size = 0;
    // SAFETY: 文字以 0 结尾，输出指针有效
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(text).as_ptr(),
            SDDL_REVISION_1,
            &mut found,
            &mut size,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((Local(found), size))
}

pub(crate) struct Engine(pub HANDLE);

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: 由 open 打开，只关闭一次
        unsafe { FwpmEngineClose0(self.0) };
    }
}

impl Engine {
    pub fn open() -> io::Result<Self> {
        let session = FWPM_SESSION0 {
            txnWaitTimeoutInMSec: 5000,
            ..Default::default()
        };
        let mut handle = ptr::null_mut();
        // SAFETY: 会话结构体和输出指针有效
        check(unsafe {
            FwpmEngineOpen0(
                ptr::null(),
                RPC_C_AUTHN_WINNT,
                ptr::null(),
                &session,
                &mut handle,
            )
        })?;
        Ok(Self(handle))
    }

    /// 系统给的这个规则编号是不是我们这一版的，拦下的算哪一类。重装规则和重启后编号会变，所以现查
    pub fn guard(&self, id: u64) -> Option<Guard> {
        static KNOWN: OnceLock<Vec<(GUID, Guard)>> = OnceLock::new();
        let known = KNOWN.get_or_init(|| {
            let all = rules().into_iter().chain(claude_rules());
            all.filter_map(|rule| Some((rule.key(), rule.guard()?)))
                .collect()
        });
        let mut found: *mut FWPM_FILTER0 = ptr::null_mut();
        // SAFETY: 查到的规则由 FwpmFreeMemory0 释放
        let key = unsafe {
            if FwpmFilterGetById0(self.0, id, &mut found) != 0 {
                return None;
            }
            let key = (*found).filterKey;
            FwpmFreeMemory0((&raw mut found).cast());
            key
        };
        let own = known.iter().find(|(own, _)| same(own, &key));
        own.map(|(_, guard)| *guard)
    }

    /// 一次改完，中途失败就全部不改
    fn change(&self, work: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        // SAFETY: 句柄有效
        check(unsafe { FwpmTransactionBegin0(self.0, 0) })?;
        // SAFETY: 事务由上面开始
        let result = work().and_then(|()| check(unsafe { FwpmTransactionCommit0(self.0) }));
        if result.is_err() {
            // SAFETY: 提交失败时事务仍然开着
            unsafe { FwpmTransactionAbort0(self.0) };
        }
        result
    }

    /// 删掉这一组的全部规则，包括别的版本装的。返回里面信任的设备
    fn clear(&self, group: &Group) -> io::Result<Vec<Net>> {
        let mut keys = vec![];
        let mut trusted = vec![];
        let mut list = ptr::null_mut();
        // SAFETY: 枚举得到的数组由 FwpmFreeMemory0 释放，枚举句柄用完关闭
        unsafe {
            check(FwpmFilterCreateEnumHandle0(self.0, ptr::null(), &mut list))?;
            let result = loop {
                let (mut found, mut count) = (ptr::null_mut(), 0);
                let code = FwpmFilterEnum0(self.0, list, 256, &mut found, &mut count);
                if code != 0 || count == 0 {
                    break check(code);
                }
                for filter in std::slice::from_raw_parts(found, count as usize) {
                    if same(&(**filter).subLayerKey, &group.sublayer) {
                        keys.push((**filter).filterKey);
                        trusted.extend(trusted_net(&**filter));
                    }
                }
                FwpmFreeMemory0((&raw mut found).cast());
            };
            FwpmFilterDestroyEnumHandle0(self.0, list);
            result?;
            for key in &keys {
                check(FwpmFilterDeleteByKey0(self.0, key))?;
            }
            let gone = |code: u32, missing: i32| match code {
                code if code == missing as u32 => Ok(()),
                code => check(code),
            };
            gone(
                FwpmSubLayerDeleteByKey0(self.0, &group.sublayer),
                FWP_E_SUBLAYER_NOT_FOUND,
            )?;
            gone(
                FwpmProviderDeleteByKey0(self.0, &group.provider),
                FWP_E_PROVIDER_NOT_FOUND,
            )?;
        }
        Ok(trusted)
    }

    /// 换成这些规则，已有的先删掉，信任的设备留着
    fn put(&self, group: &Group, rules: &[Rule]) -> io::Result<()> {
        let trusted = self.clear(group)?;
        let (access, _) = descriptor(ACCESS)?;
        let mut name = wide(group.name);
        // SAFETY: 全 0 是有效的空结构体
        let (mut provider, mut layer): (FWPM_PROVIDER0, FWPM_SUBLAYER0) = unsafe { zeroed() };
        let mut owner = group.provider;
        provider.providerKey = group.provider;
        provider.displayData.name = name.as_mut_ptr();
        provider.flags = FWPM_PROVIDER_FLAG_PERSISTENT;
        layer.subLayerKey = group.sublayer;
        layer.displayData.name = name.as_mut_ptr();
        layer.flags = FWPM_SUBLAYER_FLAG_PERSISTENT;
        layer.providerKey = &mut owner;
        // 比其他软件的先判断
        layer.weight = u16::MAX;
        // SAFETY: 结构体里的指针都活到调用结束
        unsafe {
            check(FwpmProviderAdd0(self.0, &provider, access.0))?;
            check(FwpmSubLayerAdd0(self.0, &layer, access.0))?;
        }
        rules
            .iter()
            .chain(&trusted.into_iter().map(trust).collect::<Vec<_>>())
            .try_for_each(|rule| self.add(group, rule, access.0))
    }

    fn add(&self, group: &Group, rule: &Rule, access: PSECURITY_DESCRIPTOR) -> io::Result<()> {
        // 条件里的指针指向这几个列表，要活到添加完
        let mut descriptors = vec![];
        let mut blobs = vec![];
        let mut paths = vec![];
        let mut v4 = vec![];
        let mut v6 = vec![];
        let mut conditions = vec![];
        for when in &rule.when {
            let mut condition = FWPM_FILTER_CONDITION0 {
                matchType: FWP_MATCH_EQUAL,
                // SAFETY: 全 0 是有效的空条件
                ..unsafe { zeroed() }
            };
            let value = &mut condition.conditionValue;
            match when {
                When::User(text) => {
                    let (data, size) = descriptor(text)?;
                    let mut blob = Box::new(FWP_BYTE_BLOB {
                        size,
                        data: data.0.cast(),
                    });
                    value.r#type = FWP_SECURITY_DESCRIPTOR_TYPE;
                    value.Anonymous.sd = &mut *blob;
                    condition.fieldKey = FWPM_CONDITION_ALE_USER_ID;
                    descriptors.push(data);
                    blobs.push(blob);
                }
                When::Loopback => {
                    value.r#type = FWP_UINT32;
                    value.Anonymous.uint32 = FWP_CONDITION_FLAG_IS_LOOPBACK;
                    condition.fieldKey = FWPM_CONDITION_FLAGS;
                    condition.matchType = FWP_MATCH_FLAGS_ALL_SET;
                }
                When::NotLoopback => {
                    value.r#type = FWP_UINT32;
                    value.Anonymous.uint32 = FWP_CONDITION_FLAG_IS_LOOPBACK;
                    condition.fieldKey = FWPM_CONDITION_FLAGS;
                    condition.matchType = FWP_MATCH_FLAGS_NONE_SET;
                }
                When::Program(end) => {
                    // 系统记的路径带着结尾的 0
                    let mut path = wide(end);
                    let mut blob = Box::new(FWP_BYTE_BLOB {
                        size: size_of_val(&path[..]) as u32,
                        data: path.as_mut_ptr().cast(),
                    });
                    value.r#type = FWP_BYTE_BLOB_TYPE;
                    value.Anonymous.byteBlob = &mut *blob;
                    condition.fieldKey = FWPM_CONDITION_ALE_APP_ID;
                    // 名字是前缀，实际比的是结尾，微软的文档也这样写
                    condition.matchType = FWP_MATCH_PREFIX;
                    paths.push(path);
                    blobs.push(blob);
                }
                When::Port(port) => {
                    value.r#type = FWP_UINT16;
                    value.Anonymous.uint16 = *port;
                    condition.fieldKey = FWPM_CONDITION_IP_REMOTE_PORT;
                }
                When::V4(address, prefix) => {
                    let mut net = Box::new(FWP_V4_ADDR_AND_MASK {
                        addr: (*address).into(),
                        mask: u32::MAX << (32 - prefix),
                    });
                    value.r#type = FWP_V4_ADDR_MASK;
                    value.Anonymous.v4AddrMask = &mut *net;
                    condition.fieldKey = FWPM_CONDITION_IP_REMOTE_ADDRESS;
                    v4.push(net);
                }
                When::V6(address, prefix) => {
                    let mut net = Box::new(FWP_V6_ADDR_AND_MASK {
                        addr: address.octets(),
                        prefixLength: *prefix,
                    });
                    value.r#type = FWP_V6_ADDR_MASK;
                    value.Anonymous.v6AddrMask = &mut *net;
                    condition.fieldKey = FWPM_CONDITION_IP_REMOTE_ADDRESS;
                    v6.push(net);
                }
            }
            conditions.push(condition);
        }
        let mut name = wide(rule.name);
        let mut provider = group.provider;
        // SAFETY: 全 0 是有效的空规则
        let mut filter: FWPM_FILTER0 = unsafe { zeroed() };
        filter.filterKey = rule.key();
        filter.displayData.name = name.as_mut_ptr();
        filter.providerKey = &mut provider;
        filter.subLayerKey = group.sublayer;
        filter.layerKey = match rule.v6 {
            false => FWPM_LAYER_ALE_AUTH_CONNECT_V4,
            true => FWPM_LAYER_ALE_AUTH_CONNECT_V6,
        };
        filter.flags = FWPM_FILTER_FLAG_PERSISTENT;
        filter.action.r#type = FWP_ACTION_PERMIT;
        if rule.block {
            // 不让别的软件的规则改成放行
            filter.flags |= FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT;
            filter.action.r#type = FWP_ACTION_BLOCK;
        }
        filter.weight.r#type = FWP_UINT8;
        filter.weight.Anonymous.uint8 = rule.weight;
        filter.numFilterConditions = conditions.len() as u32;
        filter.filterCondition = conditions.as_mut_ptr();
        // SAFETY: 规则里的指针都指向上面还活着的数据
        check(unsafe { FwpmFilterAdd0(self.0, &filter, access, ptr::null_mut()) })
    }
}

/// 规则里信任的设备，不是这种规则的没有
///
/// # Safety
/// `filter` 是系统查出来的，里面的指针都有效
unsafe fn trusted_net(filter: &FWPM_FILTER0) -> Option<Net> {
    // SAFETY: 名字以 0 结尾；条件的个数如实写着，类型对得上才读
    unsafe {
        let name = filter.displayData.name;
        let named = !name.is_null()
            && wide(TRUSTED)
                .iter()
                .enumerate()
                .all(|(at, char)| *name.add(at) == *char);
        if !named || filter.numFilterConditions != 1 {
            return None;
        }
        let value = &(*filter.filterCondition).conditionValue;
        if value.r#type != FWP_V4_ADDR_MASK {
            return None;
        }
        let net = &*value.Anonymous.v4AddrMask;
        Net::around(net.addr.into(), net.mask.count_ones() as u8)
    }
}

/// 装上断网保护，已有的先删掉。长期有效，要管理员
pub fn install() -> io::Result<()> {
    let engine = Engine::open()?;
    engine.change(|| engine.put(&FENCE, &rules()))
}

/// 能不能直接连局域网里的这台设备。长期有效，要管理员，要先装好断网保护
pub fn set_trusted(net: Net, on: bool) -> io::Result<()> {
    let engine = Engine::open()?;
    let (rule, (access, _)) = (trust(net), descriptor(ACCESS)?);
    engine.change(|| {
        // SAFETY: 编号在调用期间有效
        let code = unsafe { FwpmFilterDeleteByKey0(engine.0, &rule.key()) };
        if code != FWP_E_FILTER_NOT_FOUND as u32 {
            check(code)?;
        }
        match on {
            true => engine.add(&FENCE, &rule, access.0),
            false => Ok(()),
        }
    })
}

/// 规则里有没有这台设备。普通权限就能查
pub fn trusted(net: Net) -> io::Result<bool> {
    all_in_place(&[trust(net)])
}

/// 开关「Claude防护」（WFP 规则 + 日常浏览器策略）。长期有效，要管理员
pub fn block_claude(on: bool) -> io::Result<()> {
    let engine = Engine::open()?;
    engine.change(|| match on {
        true => {
            engine.clear(&CLAUDE_OFF)?;
            engine.put(&CLAUDE, &claude_rules())
        }
        false => {
            engine.clear(&CLAUDE)?;
            engine.put(&CLAUDE_OFF, &[])
        }
    })?;
    match on {
        true => claude_policy::enable(),
        false => claude_policy::disable(),
    }
}

/// 全部删掉，要管理员
pub fn remove() -> io::Result<()> {
    let engine = Engine::open()?;
    let wfp = engine.change(|| {
        [&FENCE, &CLAUDE, &CLAUDE_OFF]
            .into_iter()
            .try_for_each(|group| engine.clear(group).map(|_| ()))
    });
    let browser = claude_policy::disable();
    wfp.and(browser)
}

fn has(group: &Group) -> bool {
    let mut found = ptr::null_mut();
    // SAFETY: 查到的子层由 FwpmFreeMemory0 释放
    Engine::open().is_ok_and(|engine| unsafe {
        let code = FwpmSubLayerGetByKey0(engine.0, &group.sublayer, &mut found);
        FwpmFreeMemory0((&raw mut found).cast());
        code != FWP_E_SUBLAYER_NOT_FOUND as u32
    })
}

/// 装过任何一组（含日常浏览器策略），不管是哪个版本的
pub fn present() -> bool {
    [&FENCE, &CLAUDE, &CLAUDE_OFF].into_iter().any(has) || claude_policy::present()
}

/// 这一版的断网保护都在。普通权限就能查，不产生拦截记录
pub fn installed() -> io::Result<bool> {
    all_in_place(&rules())
}

/// 「Claude防护」开着没有，用户关掉的是假。还没装过，或者是别的版本装的，是空。普通权限就能查
pub fn claude_blocked() -> Option<bool> {
    if all_in_place(&claude_rules()).unwrap_or(false) && claude_policy::ready().unwrap_or(false) {
        return Some(true);
    }
    has(&CLAUDE_OFF).then_some(false)
}

fn all_in_place(rules: &[Rule]) -> io::Result<bool> {
    let engine = Engine::open()?;
    for rule in rules {
        let mut found: *mut FWPM_FILTER0 = ptr::null_mut();
        // SAFETY: 查到的规则由 FwpmFreeMemory0 释放
        let disabled = unsafe {
            let code = FwpmFilterGetByKey0(engine.0, &rule.key(), &mut found);
            if code == FWP_E_FILTER_NOT_FOUND as u32 {
                return Ok(false);
            }
            check(code)?;
            let flags = (*found).flags;
            FwpmFreeMemory0((&raw mut found).cast());
            flags & FWPM_FILTER_FLAG_DISABLED != 0
        };
        if disabled {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---- 标记 ----

pub(crate) fn sid(text: &str) -> io::Result<Local> {
    let mut found = ptr::null_mut();
    // SAFETY: 文字以 0 结尾，输出指针有效
    if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut found) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(found))
}

/// 标记组设成了只用于拒绝，而且是我们设的，不是浏览器的沙箱
fn has_mark(token: HANDLE) -> io::Result<bool> {
    let mut size = 0;
    // SAFETY: 第一次只查询长度，第二次的缓冲区按 usize 对齐、长度不小于 size
    let buffer = unsafe {
        GetTokenInformation(token, TokenGroups, ptr::null_mut(), 0, &mut size);
        let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token,
            TokenGroups,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        buffer
    };
    let (mark, local) = (sid(MARK)?, sid(LOCAL)?);
    let mut marked = false;
    let mut enabled = false;
    // SAFETY: 系统按 GroupCount 填好了数组，里面的 SID 指向同一个缓冲区
    unsafe {
        let groups = buffer.as_ptr().cast::<TOKEN_GROUPS>();
        let first = (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>();
        for group in std::slice::from_raw_parts(first, (*groups).GroupCount as usize) {
            let on = |flag: i32| group.Attributes & flag as u32 != 0;
            if EqualSid(group.Sid, mark.0) != 0 {
                marked = on(SE_GROUP_USE_FOR_DENY_ONLY);
            } else if EqualSid(group.Sid, local.0) != 0 {
                enabled = on(SE_GROUP_ENABLED);
            }
        }
    }
    Ok(marked && enabled)
}

fn open_token(process: HANDLE, access: u32) -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: 输出指针有效，成功后句柄交给 OwnedHandle
    unsafe {
        if OpenProcessToken(process, access, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// 这个进程带着标记，规则管得到它
pub fn marked(process: &Process) -> io::Result<bool> {
    has_mark(open_token(process.raw(), TOKEN_QUERY)?.as_raw_handle())
}

fn make_token() -> io::Result<OwnedHandle> {
    let own = open_token(
        // SAFETY: 伪句柄不用关闭
        unsafe { GetCurrentProcess() },
        TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
    )?;
    let mark = sid(MARK)?;
    let disable = SID_AND_ATTRIBUTES {
        Sid: mark.0,
        Attributes: 0,
    };
    let mut token = ptr::null_mut();
    // SAFETY: 只给一个要禁用的组，其余为空；成功后句柄交给 OwnedHandle
    let token = unsafe {
        if CreateRestrictedToken(
            own.as_raw_handle(),
            0,
            1,
            &disable,
            0,
            ptr::null(),
            0,
            ptr::null(),
            &mut token,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(token)
    };
    if !has_mark(token.as_raw_handle())? {
        return Err(io::Error::other("这种登录方式用不了断网保护"));
    }
    Ok(token)
}

/// 带标记的令牌，用来创建进程
pub(crate) fn token() -> io::Result<&'static OwnedHandle> {
    static TOKEN: OnceLock<OwnedHandle> = OnceLock::new();
    if let Some(token) = TOKEN.get() {
        return Ok(token);
    }
    let token = make_token()?;
    Ok(TOKEN.get_or_init(|| token))
}

// ---- 核对 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Blocked,
    /// 没有网络，直连也出不去
    Offline,
    Open,
}

/// 直连一个地址的结果
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Connected,
    /// 没有马上报错，等到时间也没连上
    TimedOut,
    /// Windows 报的错误
    Refused(u16),
    /// 试连的线程自己出了错
    Unknown,
}

/// 退出码的开头，说明后面是试连的结果。这一段留给程序自己用，崩溃和被结束时不会是它
const REPORT: u32 = 0x2000_0000;
/// 一个结果占多少位
const BITS: u32 = 14;
const MASK: u32 = (1 << BITS) - 1;

impl End {
    fn of(result: io::Result<TcpStream>) -> Self {
        let Err(error) = result else {
            return Self::Connected;
        };
        match error.raw_os_error().map(u32::try_from) {
            None => Self::TimedOut,
            // 1 和 2 有别的意思，连接时也不会报
            Some(Ok(code @ 3..)) => Self::read(code),
            Some(_) => Self::Unknown,
        }
    }

    fn read(code: u32) -> Self {
        match code {
            1 => Self::Connected,
            2 => Self::TimedOut,
            3..=MASK => Self::Refused(code as u16),
            _ => Self::Unknown,
        }
    }

    fn code(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::Connected => 1,
            Self::TimedOut => 2,
            Self::Refused(code) => code.into(),
        }
    }

    /// 写在日志里的
    pub fn class(self) -> &'static str {
        match (self, self.answer()) {
            (Self::Connected, _) => "connected",
            (Self::TimedOut, _) => "timeout",
            (Self::Unknown, _) => "unknown",
            (_, Answer::Blocked) => "access_denied",
            (_, Answer::Offline) => "unreachable",
            (_, Answer::Open) => "other_error",
        }
    }

    fn answer(self) -> Answer {
        let Self::Refused(code) = self else {
            return Answer::Open;
        };
        match i32::from(code) {
            WSAEACCES => Answer::Blocked,
            // 电脑没有 IPv6，或者把它整个关了，也算没有网络
            WSAENETUNREACH | WSAEHOSTUNREACH | WSAENETDOWN | WSAEADDRNOTAVAIL | WSAEAFNOSUPPORT => {
                Answer::Offline
            }
            _ => Answer::Open,
        }
    }
}

/// 用 IPv4 和 IPv6 同时直连外网，返回要用的退出码。由带标记的 `ioswitch __fence probe` 执行
pub fn attempt() -> u32 {
    let tries = OUTSIDE.map(|ip| {
        let at = SocketAddr::new(ip, 443);
        thread::spawn(move || End::of(TcpStream::connect_timeout(&at, ATTEMPT)))
    });
    report(tries.map(|it| it.join().unwrap_or(End::Unknown)))
}

fn report([v4, v6]: [End; 2]) -> u32 {
    REPORT | v4.code() << BITS | v6.code()
}

/// 不是试连写的退出码就是没做完
fn read_report(code: u32) -> Option<[End; 2]> {
    let ends = || [code >> BITS & MASK, code & MASK].map(End::read);
    (code >> (2 * BITS) == REPORT >> (2 * BITS)).then(ends)
}

/// 有一个没拦住就是没拦住
fn together(ends: [End; 2]) -> Answer {
    let answers = ends.map(End::answer);
    [Answer::Open, Answer::Blocked]
        .into_iter()
        .find(|answer| answers.contains(answer))
        .unwrap_or(Answer::Offline)
}

/// 一次试连
#[derive(Debug)]
pub struct Probe {
    pub result: Result<(), Problem>,
    /// IPv4 和 IPv6 各自的结果，没做完的没有
    pub ends: Option<[End; 2]>,
    /// 试连程序的退出码。等到时间也没退的没有
    pub exit: Option<u32>,
    /// 程序没能启动的原因
    pub error: Option<io::Error>,
    pub took: Duration,
}

/// 真的启动一个带标记的程序去连，看拦不拦得住
fn probe(cli: &Path) -> Probe {
    let run = || {
        let args = [COMMAND.into(), "probe".into()];
        let env: Vec<_> = std::env::vars_os().collect();
        let mut child = process::spawn_detached(cli, &args, &env)?;
        child.resume()?;
        let code = child.process.wait(Some(PROBE))?;
        if code.is_none() {
            child.process.kill(1);
        }
        io::Result::Ok(code)
    };
    let began = Instant::now();
    let (exit, error) = match run() {
        Ok(code) => (code, None),
        Err(error) => (None, Some(error)),
    };
    let ends = exit.and_then(read_report);
    Probe {
        result: match ends.map(together) {
            Some(Answer::Blocked | Answer::Offline) => Ok(()),
            Some(Answer::Open) => Err(Problem::Open),
            None => Err(Problem::Unfinished),
        },
        ends,
        exit,
        error,
        took: began.elapsed(),
    }
}

fn look() -> Result<(), Problem> {
    match installed()? {
        true => Ok(()),
        false => Err(Problem::Missing),
    }
}

type Check = Arc<dyn Fn() -> Result<(), Problem> + Send + Sync>;
type Try = Arc<dyn Fn() -> Probe + Send + Sync>;
type Tell = Arc<dyn Fn(Checked<'_>) + Send + Sync>;

/// 核对时看到的，用来写日志
pub enum Checked<'a> {
    /// 规则不对了，或者查不了
    Lost(&'a Problem),
    /// 规则又好了
    Back,
    Probed(&'a Probe),
}

/// 怎么核对断网保护还管用
#[derive(Clone)]
pub struct Fence {
    /// 查规则在不在，很快
    look: Check,
    /// 真的连一次
    probe: Try,
    /// 开着的时候隔多久试连，没做完时隔多久再试
    every: Duration,
    retry: Duration,
    tell: Option<Tell>,
}

impl Fence {
    /// `cli` 是同版的 ioswitch.exe，试连时由它带着标记去连
    pub fn new(cli: &Path) -> Self {
        let cli = cli.to_path_buf();
        Self::with(look, move || probe(&cli))
    }

    /// 测试用：模拟规则没装，或者规则在却拦不住
    pub fn testing(
        look: impl Fn() -> Result<(), Problem> + Send + Sync + 'static,
        probe: impl Fn() -> Result<(), Problem> + Send + Sync + 'static,
    ) -> Self {
        Self::with(look, move || Probe {
            result: probe(),
            ends: None,
            exit: None,
            error: None,
            took: Duration::ZERO,
        })
    }

    fn with(
        look: impl Fn() -> Result<(), Problem> + Send + Sync + 'static,
        probe: impl Fn() -> Probe + Send + Sync + 'static,
    ) -> Self {
        Self {
            look: Arc::new(look),
            probe: Arc::new(probe),
            every: PROBE_EVERY,
            retry: PROBE_RETRY,
            tell: None,
        }
    }

    /// 测试用：缩短试连的间隔
    pub fn paced(self, every: Duration, retry: Duration) -> Self {
        Self {
            every,
            retry,
            ..self
        }
    }

    /// 每次核对的结果都告诉它，可能在别的线程里
    pub fn telling(self, tell: impl Fn(Checked<'_>) + Send + Sync + 'static) -> Self {
        Self {
            tell: Some(Arc::new(tell)),
            ..self
        }
    }

    fn tell(&self, checked: Checked<'_>) {
        if let Some(tell) = &self.tell {
            tell(checked);
        }
    }

    /// 打开终端或网页版前核对：规则都在，而且真的拦得住
    pub fn verify(&self) -> Result<(), Problem> {
        (self.look)().inspect_err(|problem| self.tell(Checked::Lost(problem)))?;
        self.probe_now()
    }

    fn probe_now(&self) -> Result<(), Problem> {
        let probe = (self.probe)();
        self.tell(Checked::Probed(&probe));
        probe.result
    }
}

/// 开着的时候每秒查规则在不在，隔几分钟真的试连一次
pub struct Watch {
    fence: Fence,
    look: Instant,
    failed: bool,
    probe: Instant,
    /// 正在后台试连。它可能要好几秒，不能耽误查规则
    probing: Option<Receiver<Result<(), Problem>>>,
    /// 上次有结果的试连没拦住
    leaked: bool,
}

impl Watch {
    pub fn new(fence: Fence) -> Self {
        let now = Instant::now();
        Self {
            // 打开前刚试连过
            probe: now + fence.every,
            fence,
            look: now,
            failed: false,
            probing: None,
            leaked: false,
        }
    }

    /// 随时可以调用，没到时间什么也不做。连续两次都不对才返回原因：
    /// 关掉终端会丢没保存的内容，要确定失效了才关
    pub fn poll(&mut self) -> Option<Problem> {
        self.look_again().or_else(|| self.probe_again())
    }

    fn look_again(&mut self) -> Option<Problem> {
        let now = Instant::now();
        if now < self.look {
            return None;
        }
        self.look = now + LOOK_EVERY;
        let result = (self.fence.look)();
        let before = std::mem::replace(&mut self.failed, result.is_err());
        match &result {
            Err(problem) if !before => self.fence.tell(Checked::Lost(problem)),
            Ok(()) if before => self.fence.tell(Checked::Back),
            _ => {}
        }
        result.err().filter(|_| before)
    }

    fn probe_again(&mut self) -> Option<Problem> {
        let now = Instant::now();
        let Some(probing) = &self.probing else {
            if now >= self.probe {
                let (done, probing) = mpsc::channel();
                let fence = self.fence.clone();
                // 线程没起来时 done 直接丢掉，下次来看就是没做完
                let _ = thread::Builder::new().spawn(move || done.send(fence.probe_now()));
                self.probing = Some(probing);
            }
            return None;
        };
        let result = match probing.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Problem::Unfinished),
        };
        self.probing = None;
        let wait = match result {
            Ok(()) => {
                self.leaked = false;
                self.fence.every
            }
            Err(Problem::Open) if self.leaked => return Some(Problem::Open),
            // 可能是碰巧，马上再试一次
            Err(Problem::Open) => {
                self.leaked = true;
                LOOK_EVERY.min(self.fence.every)
            }
            // 不知道拦没拦住，之前没拦住的那次仍然算数
            Err(_) => self.fence.retry,
        };
        self.probe = now + wait;
        None
    }
}

/// 请求管理员确认后装上断网保护，`claude` 是连「Claude防护」也一起装上，`collect` 是给哪个用户装采集组件，
/// `nets` 是信任的设备。都装好了的不再确认。用户取消时返回 [`Refused::Cancelled`]
pub fn request_install(
    cli: &Path,
    claude: bool,
    collect: Option<&str>,
    nets: &[Net],
) -> Result<(), Refused> {
    let missing = || nets.iter().filter(|net| !trusted(**net).unwrap_or(false));
    let ready = || {
        let claude = claude && claude_blocked().is_none();
        io::Result::Ok(installed()? && !claude && missing().next().is_none())
    };
    let uncollected = collect.filter(|sid| !collector::installed_for(sid));
    if ready().unwrap_or(false) && uncollected.is_none() {
        return Ok(());
    }
    if process::current_elevated() {
        // 只影响日志，装不上时防护照常装
        if let Some(sid) = uncollected {
            let _ = collector::install(sid);
        }
        if !installed()? {
            install()?;
        }
        if claude && claude_blocked().is_none() {
            block_claude(true)?;
        }
        for net in missing() {
            set_trusted(*net, true)?;
        }
        return Ok(());
    }
    let mut args = String::from("install");
    if claude {
        args.push_str(" claude");
    }
    if let Some(sid) = collect {
        args.push_str(&format!(" {} {sid}", collector::WORD));
    }
    for net in nets {
        args.push_str(&format!(" {net}"));
    }
    elevate(cli, &args, ready)
}

/// 请求管理员确认后放行或不再放行这台设备
pub fn request_trust(cli: &Path, net: Net, on: bool) -> Result<(), Refused> {
    if trusted(net)? == on {
        return Ok(());
    }
    if process::current_elevated() {
        return Ok(set_trusted(net, on)?);
    }
    let word = if on { "trust" } else { "distrust" };
    elevate(cli, &format!("{word} {net}"), || Ok(trusted(net)? == on))
}

/// 请求管理员确认后打开或关掉「Claude防护」
pub fn request_block_claude(cli: &Path, on: bool) -> Result<(), Refused> {
    if process::current_elevated() {
        return Ok(block_claude(on)?);
    }
    let args = if on { "claude on" } else { "claude off" };
    elevate(cli, args, || Ok(claude_blocked() == Some(on)))
}

fn elevate(cli: &Path, args: &str, done: impl Fn() -> io::Result<bool>) -> Result<(), Refused> {
    let code = process::run_elevated(cli, &format!("{COMMAND} {args}"))?;
    if code != 0 || !done()? {
        return Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Mutex};

    use super::*;

    #[test]
    fn every_rule_has_its_own_key() {
        let net = |text: &str| trust(text.parse().unwrap());
        let mut keys: Vec<_> = rules()
            .iter()
            .chain(&claude_rules())
            .chain(&[net("192.168.1.0/24"), net("192.168.1.0"), net("10.0.0.1")])
            .map(|rule| {
                let key = rule.key();
                (key.data1, key.data2, key.data3, key.data4)
            })
            .collect();
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!((keys.len(), count), (25, 25));
    }

    /// 拦下的每一条都说得出是哪一类，新加的规则不会归错
    #[test]
    fn every_blocking_rule_has_its_guard() {
        let count = |rules: Vec<Rule>| {
            let mut all: Vec<_> = rules.iter().filter_map(Rule::guard).collect();
            all.sort_unstable();
            let kinds = all.chunk_by(|a, b| a == b);
            kinds.map(|own| (own[0], own.len())).collect::<Vec<_>>()
        };
        assert_eq!(
            count(rules()),
            [(Guard::Direct, 2), (Guard::LanDns, 1), (Guard::AppSsh, 1)]
        );
        assert_eq!(
            count(claude_rules()),
            [
                (Guard::ClaudeAddress, 2),
                (Guard::ClaudeProgram, 6),
                (Guard::Cowork, 2)
            ]
        );
    }

    /// 不要管理员就能打标记，子进程再启动的程序也带着
    #[test]
    fn children_carry_the_mark_and_this_process_does_not() {
        assert!(!marked(&Process::current()).unwrap());
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let env: Vec<_> = std::env::vars_os().collect();
        let args = ["/d", "/c", "cmd /d /c ping -n 9 127.0.0.1"].map(Into::into);
        let mut child = process::spawn_detached(&cmd, &args, &env).unwrap();
        assert!(marked(&child.process).unwrap());
        child.resume().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let inner = loop {
            let all = process::snapshot().unwrap();
            // 另外还有一个 conhost.exe
            let inner = all.iter().find(|entry| {
                entry.parent == child.process.id() && entry.name.eq_ignore_ascii_case("cmd.exe")
            });
            if let Some(inner) = inner {
                break Process::open(inner.pid).unwrap();
            }
            assert!(Instant::now() < end, "子进程没有启动");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(marked(&inner).unwrap());
        inner.kill(1);
        child.process.kill(1);
    }

    #[test]
    fn either_address_getting_out_means_open() {
        use Answer::{Blocked, Offline, Open};
        let refused = |code: i32| End::of(Err(io::Error::from_raw_os_error(code)));
        let denied = refused(WSAEACCES);
        let (none, slow) = (refused(WSAENETUNREACH), End::TimedOut);
        let cases = [
            (denied, denied, Blocked),
            // 没有 IPv6 的电脑
            (denied, none, Blocked),
            (denied, refused(WSAEAFNOSUPPORT), Blocked),
            (none, none, Offline),
            // 只有 IPv6 没拦住，超时和连上都算，别的错误也算
            (denied, slow, Open),
            (slow, denied, Open),
            (none, End::Connected, Open),
            (denied, refused(10061), Open),
            (denied, End::Unknown, Open),
        ];
        for (v4, v6, expected) in cases {
            assert_eq!(together([v4, v6]), expected, "{v4:?} {v6:?}");
            assert_eq!(read_report(report([v4, v6])), Some([v4, v6]));
        }
        let late = io::Error::new(io::ErrorKind::TimedOut, "connection timed out");
        assert_eq!(End::of(Err(late)), slow);
    }

    /// 失效一次可能是碰巧，连续两次才算，恢复后重新计
    #[test]
    fn watch_needs_two_failures_in_a_row() {
        let missing = || Err(Problem::Missing);
        let answers = [Ok(()), missing(), Ok(()), missing(), missing()];
        let expected = [false, false, false, false, true];
        let left = Mutex::new(answers.into_iter());
        let mut watch = Watch::new(Fence::testing(
            move || left.lock().unwrap().next().unwrap(),
            || panic!("刚打开就又试连了"),
        ));
        for (at, expected) in expected.into_iter().enumerate() {
            watch.look = Instant::now();
            assert_eq!(watch.poll().is_some(), expected, "第 {at} 次");
            assert!(watch.poll().is_none(), "没到时间不查");
        }
    }

    /// 按顺序给出试连结果，返回第几次试连后要关掉应用，和每次试连后隔多久再试
    fn probes(answers: Vec<Result<(), Problem>>) -> (Option<usize>, Vec<Duration>) {
        let count = answers.len();
        let left = Mutex::new(answers.into_iter());
        let mut watch = Watch::new(Fence::testing(
            || Ok(()),
            move || left.lock().unwrap().next().unwrap(),
        ));
        assert!(watch.probe > Instant::now() + PROBE_EVERY - Duration::from_secs(5));
        let mut waits = vec![];
        for at in 1..=count {
            assert!(
                watch.poll().is_none() && watch.probing.is_none(),
                "没到时间不试"
            );
            watch.probe = Instant::now();
            assert!(watch.poll().is_none());
            let end = Instant::now() + Duration::from_secs(10);
            while watch.probing.is_some() {
                if let Some(problem) = watch.poll() {
                    assert!(matches!(problem, Problem::Open));
                    return (Some(at), waits);
                }
                assert!(Instant::now() < end, "试连没有结果");
                thread::sleep(Duration::from_millis(1));
            }
            let wait = watch.probe.saturating_duration_since(Instant::now());
            waits.push(Duration::from_secs(wait.as_secs_f64().ceil() as u64));
        }
        (None, waits)
    }

    /// 连续两次没拦住才算。没做完的不算失效，也不抵消之前没拦住的那次
    #[test]
    fn watch_probes_again_and_needs_two_leaks_in_a_row() {
        let open = || Err(Problem::Open);
        let unfinished = || Err(Problem::Unfinished);
        assert_eq!(
            probes(vec![Ok(()), open(), Ok(()), open(), open()]),
            (
                Some(5),
                vec![PROBE_EVERY, LOOK_EVERY, PROBE_EVERY, LOOK_EVERY]
            )
        );
        assert_eq!(
            probes(vec![unfinished(), unfinished(), unfinished(), Ok(())]),
            (
                None,
                vec![PROBE_RETRY, PROBE_RETRY, PROBE_RETRY, PROBE_EVERY]
            )
        );
        assert_eq!(
            probes(vec![open(), unfinished(), open()]),
            (Some(3), vec![LOOK_EVERY, PROBE_RETRY])
        );
    }

    /// 试连卡住时照样每秒查规则
    #[test]
    fn a_slow_probe_does_not_hold_up_the_look() {
        let (_hold, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let up = Arc::new(Mutex::new(true));
        let state = up.clone();
        let mut watch = Watch::new(Fence::testing(
            move || match *state.lock().unwrap() {
                true => Ok(()),
                false => Err(Problem::Missing),
            },
            move || {
                let _ = held.lock().unwrap().recv();
                Ok(())
            },
        ));
        watch.probe = Instant::now();
        assert!(watch.poll().is_none() && watch.probing.is_some());
        *up.lock().unwrap() = false;
        watch.look = Instant::now();
        assert!(watch.poll().is_none());
        watch.look = Instant::now();
        assert!(matches!(watch.poll(), Some(Problem::Missing)));
    }

    /// 试连的程序出错或被别人结束时退出码常常是 1，不能当成没拦住
    #[test]
    fn a_killed_probe_is_not_an_answer() {
        // 正常退出、出错、Rust 崩溃、访问冲突、被调试器结束
        for code in [0, 1, 40, 101, 0xC000_0005, 0x4001_0004, u32::MAX] {
            assert_eq!(read_report(code), None, "{code:#x}");
        }
    }

    /// 每次试连都说一声，规则只在没了和又有了时说
    #[test]
    fn checks_are_told() {
        let told = Arc::new(Mutex::new(vec![]));
        let heard = told.clone();
        let answers = [Ok(()), Err(Problem::Missing), Ok(()), Ok(())];
        let left = Mutex::new(answers.into_iter());
        let fence = Fence::testing(
            move || left.lock().unwrap().next().unwrap(),
            || Err(Problem::Open),
        );
        let fence = fence.telling(move |checked| {
            heard.lock().unwrap().push(match checked {
                Checked::Lost(_) => "lost",
                Checked::Back => "back",
                Checked::Probed(probe) => {
                    assert!(matches!(probe.result, Err(Problem::Open)));
                    "probed"
                }
            });
        });
        assert!(fence.verify().is_err());
        let mut watch = Watch::new(fence);
        for _ in 0..3 {
            watch.look = Instant::now();
            assert!(watch.poll().is_none());
        }
        assert_eq!(*told.lock().unwrap(), ["probed", "lost", "back"]);
    }
}
