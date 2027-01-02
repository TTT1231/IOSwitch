//! 公开命令的参数。内部入口（窗口助手、检查程序、安装维护）在 main.rs 里单独分出，不出现在帮助里

use std::ffi::OsString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 不带参数：简要帮助和当前状态
    Brief,
    Help,
    Version,
    Status,
    Connect {
        managed: bool,
    },
    /// 后面的参数由 [`crate::log`] 认
    Log,
}

/// 后续版本才开放的子命令
const LATER: [&str; 5] = ["list", "use", "run", "check", "doctor"];

pub const HELP: &str = "IOSwitch 命令行

用法
  ioswitch                显示帮助和当前状态
  ioswitch -c             在当前窗口进入使用档案代理的子 Shell，输入 exit 返回
  ioswitch -c --managed   另开一个由 IOSwitch 管理的终端
  ioswitch -s             查看桌面端、档案和当前终端的状态
  ioswitch log            查出过什么问题：原因、影响了谁、恢复没有
  ioswitch log -h         查日志的更多用法，可以按时间、档案、账号和应用查
  ioswitch -v             查看版本
  ioswitch -h             查看帮助

长参数：--connect、--status、--version、--help";

pub const BRIEF: &str = "IOSwitch 命令行：ioswitch -c 连接档案代理，ioswitch -s 查看状态，ioswitch log 查出过什么问题，ioswitch -h 查看帮助";

pub fn parse(args: &[OsString]) -> Result<Command, String> {
    if args.is_empty() {
        return Ok(Command::Brief);
    }
    if args[0] == "log" {
        return Ok(Command::Log);
    }
    let mut operations: Vec<(&str, Command)> = vec![];
    let mut managed = false;
    for arg in args {
        let Some(text) = arg.to_str() else {
            return Err("参数里有无法识别的字符".into());
        };
        let operation = match text {
            "-h" | "--help" | "/?" => Command::Help,
            "-v" | "--version" => Command::Version,
            "-s" | "--status" => Command::Status,
            "-c" | "--connect" => Command::Connect { managed: false },
            "--managed" => {
                managed = true;
                continue;
            }
            _ if LATER.contains(&text) => return Err(format!("ioswitch {text} 暂未开放")),
            _ => return Err(format!("不认识的参数 {text}")),
        };
        if !operations.iter().any(|(_, known)| *known == operation) {
            operations.push((text, operation));
        }
    }
    let command = match operations.as_slice() {
        [] => return Err("--managed 要和 -c 一起用：ioswitch -c --managed".into()),
        [(_, command)] => *command,
        [(a, _), (b, _), ..] => return Err(format!("{a} 和 {b} 不能一起用")),
    };
    match command {
        Command::Connect { .. } => Ok(Command::Connect { managed }),
        _ if managed => Err("--managed 要和 -c 一起用：ioswitch -c --managed".into()),
        command => Ok(command),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_text(args: &[&str]) -> Result<Command, String> {
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn public_commands() {
        assert_eq!(parse_text(&[]), Ok(Command::Brief));
        for (args, expected) in [
            (&["-h"][..], Command::Help),
            (&["--help"], Command::Help),
            (&["-v"], Command::Version),
            (&["--version"], Command::Version),
            (&["-s"], Command::Status),
            (&["--status"], Command::Status),
            (&["-c"], Command::Connect { managed: false }),
            (&["--connect"], Command::Connect { managed: false }),
            (&["-c", "--managed"], Command::Connect { managed: true }),
            (
                &["--managed", "--connect"],
                Command::Connect { managed: true },
            ),
            (&["-s", "--status"], Command::Status),
            (&["log"], Command::Log),
            (&["log", "show", "1", "--json"], Command::Log),
        ] {
            assert_eq!(parse_text(args), Ok(expected), "{args:?}");
        }
    }

    #[test]
    fn wrong_usage_is_explained() {
        assert!(
            parse_text(&["--managed"])
                .unwrap_err()
                .contains("-c --managed")
        );
        assert!(
            parse_text(&["-s", "--managed"])
                .unwrap_err()
                .contains("-c --managed")
        );
        assert_eq!(
            parse_text(&["-c", "-s"]).unwrap_err(),
            "-c 和 -s 不能一起用"
        );
        assert_eq!(parse_text(&["--x"]).unwrap_err(), "不认识的参数 --x");
        assert_eq!(parse_text(&["run"]).unwrap_err(), "ioswitch run 暂未开放");
    }
}
