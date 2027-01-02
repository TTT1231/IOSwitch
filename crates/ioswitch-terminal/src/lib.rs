//! IOSwitch 桌面端和 `ioswitch` 命令共用的受管终端规则。
//! 不依赖 Tauri、档案存储和 Mihomo，两个工程各自编译和测试。

#[cfg(test)]
use clean_env as _;

pub mod account;
pub mod agy;
pub mod check;
pub mod claude;
#[cfg(windows)]
pub mod claude_policy;
pub mod codex;
#[cfg(windows)]
pub mod collector;
pub mod commands;
#[cfg(windows)]
pub mod cowork;
#[cfg(windows)]
pub mod direct;
pub mod env;
pub mod erase;
#[cfg(windows)]
pub mod fence;
#[cfg(windows)]
pub mod junction;
#[cfg(windows)]
mod keep;
#[cfg(windows)]
pub mod lan;
#[cfg(windows)]
pub mod language;
pub mod leftover;
pub mod links;
pub mod npm;
#[cfg(windows)]
pub mod pipe;
pub mod powershell;
#[cfg(windows)]
pub mod process;
pub mod protocol;
pub mod remote;
pub mod shell;
pub mod ssh;
pub mod tools;
pub mod vscode;
#[cfg(windows)]
pub mod webrtc;
#[cfg(windows)]
pub mod zone;
