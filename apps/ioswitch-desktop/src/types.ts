/** 后端快照的结构，与 src-tauri 里的同名类型对应 */
export type Status = "stopped" | "starting" | "running" | "failed";

/** 激活后检查 Claude 看到的出口和 DNS 在不在支持地区。`checking` 是还在查 */
export type CheckStatus = "checking" | "passed" | "failed" | "unexecuted";

/** 一个地址在哪、属于谁、被哪些网站看到 */
export interface CheckHost {
    ip: string;
    /** 国家或地区代码，还没查到时为空 */
    country: string | null;
    /** 城市，照检测网站的写法 */
    place: string | null;
    isp: string | null;
    asn: number | null;
    /** 例如 claude.ai、browserleaks */
    seen_by: string[];
    /** 在不在 Claude 支持的地区，查不到时为空 */
    supported: boolean | null;
}

export interface CheckItem {
    /** 出口、Claude、DNS */
    name: string;
    /** 还在查时是 `checking`，已经看到的地址照常列出 */
    status: CheckStatus;
    /** 国家或地区代码，不在支持地区的排在前面 */
    regions: string[];
    /** 出口、网站看到的地址、DNS 服务器 */
    hosts: CheckHost[];
    /** 没查完的原因 */
    problem: string | null;
}

/** IPPure 对它看到的地址的评估，不参与判定 */
export interface Quality {
    ip: string;
    /** 0 到 100，越低越干净 */
    score: number;
    residential: boolean;
    broadcast: boolean;
}

/** ipapi.is 对出口的安全检测。VPN 服务商、情报源数量只在有记录时返回 */
export interface Security {
    vpn: boolean;
    /** 例如 NordVPN */
    vpn_service: string | null;
    proxy: boolean;
    tor: boolean;
    crawler: boolean;
    abuser: boolean;
    /** 命中的恶意情报源数量，只在有滥用记录时有（ipapi.is 的 abuser.source_count） */
    abuse_hits: number | null;
    /** 查过的情报源总数（abuser.total_sources），界面不显示 */
    abuse_sources: number | null;
    /** 所属组织的滥用评分（company.abuser_score），例如 "0.0098 (Elevated)" */
    company_abuse: string | null;
}

/** 一个 Google 页面投的票，两项都空是还在查 */
export interface GoogleVote {
    /** 例如 accounts.google.com */
    site: string;
    /** 问的是哪一页，例如登录页 */
    page: string;
    country: string | null;
    problem: string | null;
}

/** Google 把出口认成哪里，按票数定，不参与判定。`split` 是票数一样多，`unknown` 是一票都没有，两种都是 ASN 注册地也帮不上 */
export interface Google {
    status: "checking" | "decided" | "split" | "unknown";
    country: string | null;
    /** 页面都查不到，`country` 是按 ASN 注册地推测的 */
    guessed: boolean;
    votes: GoogleVote[];
}

/** 查到的内容或没查到的原因，两项都空是还在查 */
export interface Field {
    value: string | null;
    problem: string | null;
}

/** 登记机构（RDAP）里的记录，不参与判定 */
export interface Registration {
    /** 地址段的分配状态，照登记机构的写法，例如 "ASSIGNED PA"、"DIRECT ALLOCATION" */
    status: Field;
    /** 登记单位的地址，一行写完。是单位在哪，不是 IP 在哪 */
    address: Field;
    /** 在地图上找什么，比地址晚一点有。`exact` 为假时 Google 认不出门牌，只显示所在的路、区、城市或国家 */
    map: { query: string; exact: boolean } | null;
    /** ASN 注册在哪个国家或地区，两位代码 */
    asn_country: Field;
}

/** hosts 文件里改写了平台域名的一行 */
export interface HostsMapping {
    domain: string;
    ip: string;
    line: number;
}

export interface IpCheck {
    /** 三项都查完之前是 `checking`，查完一项先显示一项 */
    status: CheckStatus;
    exit: string;
    items: CheckItem[];
    quality: Quality | null;
    quality_problem: string | null;
    security: Security | null;
    security_problem: string | null;
    /** 密钥有问题时请用户重新填：missing 没填，invalid 无效 */
    security_key: "missing" | "invalid" | null;
    /** 这两项可能比 `status` 晚一点查完 */
    google: Google;
    registration: Registration;
    /** 不参与判定，也不影响 `status` */
    hosts: { file: string; mappings: HostsMapping[]; unreadable: boolean };
}

export interface Endpoint {
    proxy_port: number;
    controller_port: number;
    core_pid: number;
}

export interface Failure {
    at: number;
    reason: string;
}

export interface Subscription {
    interval: number;
    updated: number | null;
    failure: Failure | null;
    missing: boolean;
}

export type BrowserId = "edge" | "chrome";

export type Platform = "GPT" | "Claude" | "Gemini";

/** `own` 是关了跟随、沿用浏览器设置，`unknown` 是缺少可比的数据 */
export interface CheckedItem {
    result: "same" | "different" | "unknown" | "own";
    expected: string | null;
    actual: string | null;
}

/** 一个账号的网页版。`open` 为假时还在后台核对 */
export interface WebState {
    account: string;
    browser: BrowserId;
    open: boolean;
    check: { exit: CheckedItem; language: CheckedItem; timezone: CheckedItem } | null;
}

export interface SavedAccount {
    id: string;
    kind: Platform;
    name: string;
    browser: BrowserId;
}

export interface BrowserEntry {
    id: BrowserId;
    name: string;
    available: boolean;
    /** 正在用的程序，没装时为空 */
    program: string;
    /** 电脑上装了的几个版本 */
    versions: { name: string; program: string }[];
}

export interface ManagerState {
    status: Status;
    profile: string | null;
    endpoint: Endpoint | null;
    exit_ip: string | null;
    ip_check: IpCheck | null;
    apps: string[];
    web: WebState[];
    /** 账号的桌面应用，`open` 为假时还在打开 */
    desktop: { account: string; open: boolean }[];
    subscriptions: Subscription[];
    /** 线路连续连不上：机场节点连不上，或者机场节点通、出口节点连不上 */
    stalled: "node" | "exit" | null;
    error: string | null;
}

/** 档案只记用哪个代理、选哪个节点 */
export interface Profile {
    id: string;
    name: string;
    proxy: string;
    node: string;
    activated: boolean;
    accounts: SavedAccount[];
    /** 默认 CLI 账号的编号，终端里的 `codex` 用它 */
    cli: string | null;
    /** 同上，`agy` 用的 */
    gemini_cli: string | null;
    /** 同上，`claude` 用的 */
    claude_cli: string | null;
}

export interface Node {
    name: string;
    kind: string;
    relay: string | null;
}

export interface Proxy {
    id: string;
    name: string;
    kind: "url" | "file";
    host: string | null;
    updated: number | null;
    /** 流量按字节，到期时间按秒 */
    usage: { used: number; total: number; expire: number | null } | null;
    auto_update: boolean;
    interval_minutes: number;
    failure: Failure | null;
    error: string | null;
    updating: boolean;
    nodes: Node[];
    /** 毫秒，0 表示超时，null 表示还在测 */
    delays: Record<string, number | null>;
    testing: boolean;
}

/** Clash Verge 里还没导入的配置 */
export interface Importable {
    uid: string;
    name: string;
    kind: "url" | "file";
}

export interface AppEntry {
    id: string;
    name: string;
    available: boolean;
    reason: string | null;
}

export type Window = "windows-terminal" | "wezterm" | "alacritty" | "mintty" | "console" | "custom";

export type ShellId = "powershell" | "cmd" | "git-bash";

/** 没设过的项是自动选的结果，找不到时路径为空 */
export interface ShellSettings {
    id: ShellId;
    name: string;
    program: string;
    /** 电脑上找到的几个版本，只有 PowerShell 有 */
    versions: { name: string; program: string }[];
    /** 实际会用的窗口 */
    window: Window;
    /** 电脑上能用的窗口，按默认顺序，不含“其他” */
    windows: { id: Window; name: string }[];
    /** 选过但现在找不到的窗口，这时 `window` 是自动换上的 */
    window_missing: string | null;
    /** 选“其他”时的终端程序，文件不在了就为空 */
    terminal: string;
    terminal_args: string;
}

export interface Snapshot {
    manager: ManagerState;
    profiles: Profile[];
    current: string | null;
    proxies: Proxy[];
    importable: Importable[];
    core_file: string;
    core_available: boolean;
    apps: AppEntry[];
    resuming: boolean;
    shells: ShellSettings[];
    confirm_quit: boolean;
    /** 断网保护装好了、规则都在 */
    fence: boolean;
    /** 「Claude防护」开着没有，还没装过是 null */
    block_claude: boolean | null;
    /** 填过 ipapi.is 密钥时是它的后四位，太短时为空字符串；没填是 null */
    ipapi_key_tail: string | null;
    browsers: BrowserEntry[];
    webrtc_guard: boolean;
    /** 网页版和终端的语言跟随出口地区 */
    follow_language: boolean;
    /** 网页版拒绝广告和跟踪的域名 */
    block_trackers: boolean;
    /** Windows 和终端的时区跟随出口，`timezone_failed` 是没能改 */
    follow_timezone: boolean;
    timezone_failed: boolean;
    /** Windows 现在的时区和出口的一不一样，还不知道出口的时区时是 null */
    timezone_matches: boolean | null;
    /** Windows 的语言跟随出口，`system_language_failed` 是没能改 */
    follow_system_language: boolean;
    system_language_failed: boolean;
    /** 浏览器数据的存放位置，`browsers_moved` 是用户自己选的 */
    browsers_dir: string;
    browsers_moved: boolean;
    /** 自动打开时没能打开的：网页版、桌面应用，和桌面应用里点开的网页。`seq` 递增 */
    web_failures: {
        seq: number;
        what: "web" | "desktop" | "link" | "home" | "unguarded" | "same";
        account: string;
        message: string;
    }[];
    /** 终端里打开的网页，等用户选账号。认不出平台时 `kind` 为空，只是打开浏览器时 `host` 是空的 */
    link: { seq: number; host: string; path: string; kind: Platform | null } | null;
    /** 局域网里信任的设备 */
    trusted: Device[];
    /** 终端或桌面应用要连局域网里的一台设备，等用户决定 */
    lan: ({ seq: number } & Device) | null;
    /** 最近一次拦下从外面打开的桌面应用，`seq` 递增 */
    outside: { seq: number; kind: Platform } | null;
    /** 拦不拦从外面打开的 */
    guard_chatgpt: boolean;
    guard_antigravity: boolean;
    guard_claude: boolean;
    /** 账号的登录和额度，按账号编号 */
    quotas: Record<string, Quota>;
}

export interface Device {
    /** IP，本机虚拟机是整个网段 */
    net: string;
    /** 本机虚拟机的名字 */
    name?: string;
}

export interface Quota {
    signed_in: boolean;
    /** 联网查过一次才有 */
    email: string | null;
    /** 官方给的套餐代号 */
    plan: string | null;
    /** 每段时间已用的百分比，`reset` 是恢复时间，毫秒 */
    windows: { minutes: number; used: number; reset: number | null }[];
    /** 恢复时间来自哪次记录，旧版保存的额度没有来源 */
    reset_source: { local: number } | { online: number } | null;
    week_check: { online_at: number; local_reset: number | null } | null;
    /** 什么时候的数，毫秒 */
    at: number | null;
    checking: boolean;
    /** 上次联网没查到的原因 */
    problem: string | null;
}
