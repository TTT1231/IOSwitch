//! 编译给 Windows PowerShell 5.1 用的小模块，嵌进 ioswitch.exe，由 `__shims` 写出来。
//! 用 Windows 自带的 .NET Framework 编译器，不用另装工具

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const SOURCE: &str = "shims/IOSwitch.cs";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={SOURCE}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("IOSwitch.dll");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        fs::write(out, "").unwrap();
        return;
    }
    let dotnet = Path::new(&env::var_os("SystemRoot").unwrap()).join("Microsoft.NET");
    let compiler = ["Framework64", "FrameworkArm64", "Framework"]
        .map(|dir| dotnet.join(dir).join(r"v4.0.30319\csc.exe"))
        .into_iter()
        .find(|file| file.is_file())
        .expect("没有找到 Windows 自带的 csc.exe");
    let library = fs::read_dir(dotnet.join(r"assembly\GAC_MSIL\System.Management.Automation"))
        .expect("没有找到 Windows PowerShell 5.1")
        .flatten()
        .map(|dir| dir.path().join("System.Management.Automation.dll"))
        .find(|file| file.is_file())
        .expect("没有找到 System.Management.Automation.dll");
    let with = |name: &str, path: &Path| format!("{name}{}", path.display());
    let status = Command::new(compiler)
        .args(["/nologo", "/target:library", "/optimize+", "/warnaserror+"])
        .arg(with("/out:", &out))
        .arg(with("/reference:", &library))
        .arg(SOURCE.replace('/', r"\"))
        .status()
        .unwrap();
    assert!(status.success(), "{SOURCE} 编译失败");
}
