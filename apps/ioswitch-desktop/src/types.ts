/** 后端快照的结构，与 src-tauri 里的同名类型对应 */
export type Status = "stopped" | "starting" | "running" | "failed";

export interface Check {
    name: string;
    value: string;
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

export interface ManagerState {
    status: Status;
    profile: string | null;
    endpoint: Endpoint | null;
    exit_ip: string | null;
    checks: Check[];
    apps: string[];
    subscriptions: Subscription[];
    error: string | null;
}

/** 档案只记用哪个代理、选哪个节点 */
export interface Profile {
    id: string;
    name: string;
    proxy: string;
    node: string;
    activated: boolean;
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

export interface Snapshot {
    manager: ManagerState;
    profiles: Profile[];
    current: string | null;
    proxies: Proxy[];
    importable: Importable[];
    log_file: string;
    core_file: string;
    core_available: boolean;
    probe_log_file: string;
    apps: AppEntry[];
    resuming: boolean;
}
