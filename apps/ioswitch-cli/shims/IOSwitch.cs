using System;
using System.Management.Automation;
using System.Net;

// Windows PowerShell 5.1 第一次用到 irm、iwr、New-Object 等命令时加载，见 ioswitch_terminal::powershell。
// 编译器是系统自带的，只认 C# 5
public sealed class Setup : IModuleAssemblyInitializer
{
    // 出错会让这几个命令整个用不了，什么情况都不能抛异常
    public void OnImport()
    {
        try
        {
            Uri proxy;
            string value = Environment.GetEnvironmentVariable("https_proxy");
            // 脚本自己设过代理的不动。没设过时是系统代理，类型不是 WebProxy
            if (WebRequest.DefaultWebProxy is WebProxy
                || !Uri.TryCreate(value, UriKind.Absolute, out proxy)
                || proxy.Scheme != Uri.UriSchemeHttp)
                return;
            string[] local = { @"^https?://(localhost|127\.0\.0\.1)([:/]|$)" };
            WebRequest.DefaultWebProxy = new WebProxy(proxy, false, local);
        }
        catch (Exception) { }
    }
}
