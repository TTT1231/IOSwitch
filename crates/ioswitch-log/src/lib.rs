//! 结构化日志，用来在出问题后还原程序内部发生过什么。
//!
//! - 每条是一个 JSON 对象，按分类追加到 `logs/<分类>/`，写满 1 MB 换新文件，不改也不删已有的。
//! - 记录只是放进有上限的队列，由后台线程写盘。写不进去时丢掉并记数，不影响调用的一方。
//! - 平时的细节（trace 和 debug）只留在内存里，出了故障才连同之后的 30 秒一起写进 `diagnostic`。
//! - 没核对过的文字放不进来，见 [`Value`]。

#[cfg(test)]
use clean_env as _;

mod crash;
mod event;
mod file;
mod log;
pub mod read;
mod scope;

pub use crash::{Running, watch_tool};
pub use event::{Category, Event, Id, Level, Outcome, Safety, Value};
pub use log::{Log, Options};
pub use scope::{Entered, Operation};
