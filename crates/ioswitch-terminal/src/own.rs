//! 用户目录下原来的 `.claude` 和 `.codex` 里有没有东西。在用户目录里运行时，它们会被当成项目的配置，
//! 登录、代理、技能和 Hooks 几个账号都会用到。没有这个文件夹，或者里面是空的，就不用拦。

use std::{fs, io, path::Path};

use serde_json::Value;

/// 官方安装程序自己会写的设置，只管更新
const INSTALLED: [&str; 3] = ["$schema", "autoUpdatesChannel", "minimumVersion"];

/// 用户目录下的 `.claude`。只装过 Claude Code、没用过的不算
pub fn claude(home: &Path) -> bool {
    let settings = home.join(r".claude\settings.json");
    any(&home.join(".claude"), &|file| {
        file == settings && only_installed(file)
    })
}

/// 用户目录下的 `.codex`
pub fn codex(home: &Path) -> bool {
    any(&home.join(".codex"), &|_| false)
}

fn only_installed(file: &Path) -> bool {
    let text = fs::read_to_string(file).unwrap_or_default();
    match serde_json::from_str(&text) {
        Ok(Value::Object(all)) => all.keys().all(|key| INSTALLED.contains(&&**key)),
        _ => false,
    }
}

/// 里面有没有文件，`skip` 认出来的不算。看不了的算有，链接也算
fn any(dir: &Path, skip: &impl Fn(&Path) -> bool) -> bool {
    let kind = match dir.symlink_metadata() {
        Err(error) => return error.kind() != io::ErrorKind::NotFound,
        Ok(data) => data.file_type(),
    };
    if !kind.is_dir() {
        return !skip(dir);
    }
    match fs::read_dir(dir) {
        Err(_) => true,
        Ok(mut all) => all.any(|entry| entry.map_or(true, |entry| any(&entry.path(), skip))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_with_something_in_them_count() {
        let home = std::env::temp_dir().join(format!("ioswitch-own-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        assert!(!claude(&home) && !codex(&home), "没有文件夹");
        fs::create_dir_all(home.join(r".claude\skills\空的")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        assert!(!claude(&home) && !codex(&home), "文件夹是空的");

        let settings = home.join(r".claude\settings.json");
        for (text, counts) in [
            ("{}", false),
            (r#"{"autoUpdatesChannel":"latest"}"#, false),
            (r#"{"autoUpdatesChannel":"latest","hooks":{}}"#, true),
            (r#"{"env":{"HTTPS_PROXY":"x"}}"#, true),
            ("写坏了", true),
        ] {
            fs::write(&settings, text).unwrap();
            assert_eq!(claude(&home), counts, "{text}");
        }
        fs::remove_file(&settings).unwrap();
        // 几个账号会一起用到的，不只是登录
        for file in [
            r".claude\skills\空的\SKILL.md",
            r".claude\CLAUDE.md",
            r".claude\.credentials.json",
            r".claude\plugins\settings.json",
        ] {
            let file = home.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "{}").unwrap();
            assert!(claude(&home), "{}", file.display());
            fs::remove_file(file).unwrap();
        }
        assert!(!claude(&home));
        fs::write(home.join(r".codex\hooks.json"), "{}").unwrap();
        assert!(codex(&home));
        fs::remove_dir_all(home).unwrap();
    }
}
