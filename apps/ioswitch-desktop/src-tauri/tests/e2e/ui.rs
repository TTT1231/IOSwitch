//! 仅操作本轮启动的 PID。窗口、托盘和菜单走 Win32 消息，网页里的按钮和弹窗走 UI Automation。
//! 不移动鼠标，不向前台窗口发全局按键。图标被折叠时临时展开通知区。
use crate::{Check, verdict::Verdict::*};
use std::{
    ptr, thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND as AutomationHwnd,
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
        IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
        IUIAutomationValuePattern, ToggleState_On, TreeScope_Descendants, UIA_ButtonControlTypeId,
        UIA_CONTROLTYPE_ID, UIA_CheckBoxControlTypeId, UIA_EditControlTypeId,
        UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_ListItemControlTypeId,
        UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId, UIA_SelectionItemPatternId,
        UIA_TextControlTypeId, UIA_TogglePatternId, UIA_ValuePatternId,
    },
};
use windows::core::BSTR;
use windows_sys::{
    Win32::{
        Foundation::{HWND, RECT, S_OK},
        UI::{
            Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

// tray-icon 0.27 在 Windows 上注册的通知区回调消息。库会先向 Explorer 查询
// 自己的图标位置，图标不存在时不会派发点击，也不会弹出 TrackPopupMenu。
const TRAY_CALLBACK: u32 = 6002;
// 同一个计数器先给图标字符串编号，再给窗口图标编号，首个图标的编号固定是 2。
const TRAY_ID: u32 = 2;
// Windows 10 任务栏“显示隐藏的图标”按钮的控件编号。
const CHEVRON_ID: i32 = 1502;
// 系统文件选择器里文件名组合框的控件编号。
const FILE_NAME_ID: i32 = 1148;
pub const ADDRESS: &str = "订阅地址或文件路径";
// 系统菜单窗口按序号选中和执行菜单项的消息。用户正在别的窗口工作时，菜单拿不到前台，
// UI Automation 的 Invoke 会没有效果，这两个消息不受影响。
const MN_SELECTITEM: u32 = 0x01E5;
const MN_DBLCLK: u32 = 0x01F1;

pub fn wait<T>(secs: u64, why: &'static str, mut poll: impl FnMut() -> Option<T>) -> Check<T> {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = poll() {
            return Ok(v);
        }
        if Instant::now() >= end {
            return Err((Failed, why));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn owned(hwnd: HWND, pid: u32) -> bool {
    let mut owner = 0;
    // SAFETY: owner 指向有效的 u32，失效的窗口返回 0。
    unsafe { GetWindowThreadProcessId(hwnd, &mut owner) != 0 && owner == pid }
}

fn window(pid: u32, class: &str) -> Option<HWND> {
    let value: Vec<_> = class.encode_utf16().chain(Some(0)).collect();
    let (class, title) = if class == "IOSwitch" {
        (ptr::null(), value.as_ptr())
    } else {
        (value.as_ptr(), ptr::null())
    };
    let mut hwnd = ptr::null_mut();
    loop {
        // SAFETY: class 在调用时有效，空父窗口表示查找顶层窗口。
        hwnd = unsafe { FindWindowExW(ptr::null_mut(), hwnd, class, title) };
        if hwnd.is_null() {
            return None;
        }
        if owned(hwnd, pid) {
            return Some(hwnd);
        }
    }
}

fn post(pid: u32, hwnd: HWND, msg: u32, item: usize, param: isize) -> Check {
    // SAFETY: 消息只含整数，并在发送前复查归属。
    if !owned(hwnd, pid) || unsafe { PostMessageW(hwnd, msg, item, param) } == 0 {
        return Err((Failed, "目标窗口已关闭或不属于本次验收"));
    }
    Ok(())
}

/// 节点名后面的延迟：还没测时是空的，测试中是“…”
fn is_delay(text: &str) -> bool {
    let text = text.trim();
    matches!(text, "" | "…" | "超时") || text.bytes().all(|byte| byte.is_ascii_digit())
}

/// 单选项和菜单项没有 Invoke，用 SelectionItem 选中
fn select(item: &IUIAutomationElement) -> Check {
    // SAFETY: 元素失效或不支持时返回错误
    unsafe {
        item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .and_then(|item| item.Select())
    }
    .map_err(|_| (Failed, "无法选中界面上的选项"))
}

/// 退出确认框里怎么选
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Cancel,
    Quit,
    /// 勾上“不再提醒”再退出
    Quiet,
}

const QUIT_TITLE: &str = "退出 IOSwitch？";

pub struct Com;

impl Com {
    pub fn start() -> Check<Self> {
        // SAFETY: 驱动在单一线程内创建并释放 COM 对象。
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|_| (Unexecuted, "需要 Windows UI Automation"))?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: 仅在初始化成功后构造，最后释放。
        unsafe { CoUninitialize() }
    }
}

/// 通知区的“显示隐藏的图标”。点菜单时收起它会冲掉菜单命令，所以整轮保持展开，
/// 结束时再恢复成开始时的样子。
pub struct Overflow(bool);

impl Overflow {
    pub fn keep() -> Self {
        Self(Self::shown())
    }

    fn shown() -> bool {
        // SAFETY: 类名以 0 结尾，窗口不存在时返回空句柄。
        unsafe {
            let flyout = FindWindowW(w!("NotifyIconOverflowWindow"), ptr::null());
            !flyout.is_null() && IsWindowVisible(flyout) != 0
        }
    }

    fn set(show: bool) -> Check {
        if Self::shown() == show {
            return Ok(());
        }
        // SAFETY: 类名以 0 结尾，逐级查找任务栏的子窗口，找不到时返回空句柄。
        let chevron = unsafe {
            let taskbar = FindWindowW(w!("Shell_TrayWnd"), ptr::null());
            let area = FindWindowExW(taskbar, ptr::null_mut(), w!("TrayNotifyWnd"), ptr::null());
            if area.is_null() {
                ptr::null_mut()
            } else {
                FindWindowExW(area, ptr::null_mut(), w!("Button"), ptr::null())
            }
        };
        // SAFETY: 句柄来自上面的查找，失效时返回 0。只投递不含指针的按钮点击。
        unsafe {
            if chevron.is_null() || GetDlgCtrlID(chevron) != CHEVRON_ID {
                return Err((Unexecuted, "找不到任务栏通知区的展开按钮"));
            }
            PostMessageW(chevron, BM_CLICK, 0, 0);
        }
        wait(2, "通知区没有展开或收起", || {
            (Self::shown() == show).then_some(())
        })
    }
}

impl Drop for Overflow {
    fn drop(&mut self) {
        let _ = Self::set(self.0);
    }
}

pub struct Ui {
    pid: u32,
    main: HWND,
    tray: HWND,
    automation: IUIAutomation,
}

impl Ui {
    /// 图标折叠时 Explorer 查不到位置，tray-icon 会丢弃点击，需要先展开通知区。
    fn reveal(&self) -> Check {
        let icon = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.tray,
            uID: TRAY_ID,
            ..Default::default()
        };
        let located = || {
            let mut rect = RECT::default();
            // SAFETY: 两个结构在调用期间有效，cbSize 与类型一致。
            unsafe { Shell_NotifyIconGetRect(&icon, &mut rect) == S_OK }
        };
        if located() {
            return Ok(());
        }
        Overflow::set(true)?;
        wait(3, "通知区没有显示验收图标", || {
            located().then_some(())
        })
    }

    pub fn find(pid: u32) -> Check<Self> {
        // SAFETY: 调用方已初始化 COM。
        let automation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| (Unexecuted, "无法连接 Windows UI Automation"))?;
        let main = wait(25, "未出现 IOSwitch 主窗口", || {
            window(pid, "IOSwitch")
        })?;
        let tray = wait(20, "未创建托盘图标", || window(pid, "tray_icon_app"))?;
        let ui = Self {
            pid,
            main,
            tray,
            automation,
        };
        ui.visible(true)?;
        Ok(ui)
    }

    fn control(
        &self,
        hwnd: HWND,
        kind: UIA_CONTROLTYPE_ID,
        name: &str,
    ) -> Option<IUIAutomationElement> {
        self.search(hwnd, kind, |v| v == name)
    }

    fn search(
        &self,
        hwnd: HWND,
        kind: UIA_CONTROLTYPE_ID,
        matches: impl Fn(&str) -> bool,
    ) -> Option<IUIAutomationElement> {
        if !owned(hwnd, self.pid) {
            return None;
        }
        // SAFETY: 仅搜索本进程拥有的目标窗口的可访问性子树，元素可随刷新失效。
        unsafe {
            let root = self
                .automation
                .ElementFromHandle(AutomationHwnd(hwnd))
                .ok()?;
            let all = self.automation.CreateTrueCondition().ok()?;
            let elements = root.FindAll(TreeScope_Descendants, &all).ok()?;
            (0..elements.Length().ok()?)
                .filter_map(|i| elements.GetElement(i).ok())
                .find(|e| {
                    e.CurrentControlType().ok() == Some(kind)
                        && e.CurrentIsEnabled().is_ok_and(|enabled| enabled.as_bool())
                        && e.CurrentName()
                            .is_ok_and(|v| matches(&v.to_string().replace('\r', "")))
                })
        }
    }

    fn click(&self, hwnd: HWND, kind: UIA_CONTROLTYPE_ID, name: &str, secs: u64) -> Check {
        let element = wait(secs, "未找到可用的界面控件", || {
            self.control(hwnd, kind, name)
        })
        .inspect_err(|_| eprintln!("控件  {name}"))?;
        // SAFETY: 按控件实际提供的 Invoke 模式执行，不猜测屏幕坐标。
        unsafe {
            element
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .and_then(|invoke| invoke.Invoke())
        }
        .map_err(|_| (Failed, "无法调用界面控件"))
    }

    pub fn press(&self, name: &str) -> Check {
        self.click(self.main, UIA_ButtonControlTypeId, name, 10)
    }

    /// 代理卡片的名字后面还有来源和更新时间
    pub fn open_card(&self, name: &str) -> Check {
        let start = format!("{name} ");
        let card = wait(10, "没有出现导入的代理", || {
            self.search(self.main, UIA_ButtonControlTypeId, |v| {
                v.starts_with(&start)
            })
        })?;
        // SAFETY: 按控件实际提供的 Invoke 模式执行
        unsafe {
            card.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .and_then(|invoke| invoke.Invoke())
        }
        .map_err(|_| (Failed, "无法打开代理"))
    }

    /// 代理的节点列表。节点名后面紧跟延迟
    pub fn lists(&self, node: &str) -> Check {
        wait(20, "代理里没有预期的节点", || {
            self.search(self.main, UIA_ListItemControlTypeId, |v| {
                v.strip_prefix(node).is_some_and(is_delay)
            })
        })
        .map(|_| ())
    }

    fn field(&self, name: &str) -> Check<IUIAutomationValuePattern> {
        wait(10, "没有找到输入框", || {
            let input = self.control(self.main, UIA_EditControlTypeId, name)?;
            // SAFETY: 输入框提供 Value 模式，元素失效时返回错误
            unsafe { input.GetCurrentPatternAs(UIA_ValuePatternId) }.ok()
        })
    }

    /// 通过 UI Automation 填写网页输入框，不模拟键盘
    pub fn fill(&self, name: &str, text: &str) -> Check {
        let field = self.field(name)?;
        // SAFETY: 字符串在调用期间有效
        unsafe { field.SetValue(&BSTR::from(text)) }.map_err(|_| (Failed, "无法填写输入框"))
    }

    pub fn choose(&self, node: &str) -> Check {
        let option = wait(10, "新建档案里没有指定节点", || {
            self.search(self.main, UIA_RadioButtonControlTypeId, |v| {
                // 名称和延迟之间有空格，避免把“香港 10”当成“香港 1”
                v.strip_prefix(node).is_some_and(|rest| {
                    (rest.is_empty() || rest.starts_with(' ')) && is_delay(rest)
                })
            })
        })?;
        select(&option)
    }

    /// 点「选择文件」，在系统的文件选择器里填入路径并打开，返回界面收到的路径
    pub fn pick_file(&self, file: &str) -> Check<String> {
        self.press("选择文件")?;
        let dialog = wait(15, "没有弹出文件选择器", || {
            window(self.pid, "#32770")
        })?;
        // 文件列表出现前点「打开」，系统会丢掉路径里的目录
        wait(10, "文件选择器没有加载完", || {
            // SAFETY: 只搜索本次打开的对话框，元素可随刷新失效
            unsafe {
                let root = self
                    .automation
                    .ElementFromHandle(AutomationHwnd(dialog))
                    .ok()?;
                let all = self.automation.CreateTrueCondition().ok()?;
                let elements = root.FindAll(TreeScope_Descendants, &all).ok()?;
                (0..elements.Length().ok()?)
                    .filter_map(|i| elements.GetElement(i).ok())
                    .any(|e| e.CurrentClassName().is_ok_and(|v| v == "UIItemsView"))
                    .then_some(())
            }
        })?;
        // 文件名输入框和「打开」按钮的编号固定，不随系统语言变化
        let name = wait(10, "文件选择器没有文件名输入框", || {
            // SAFETY: 找不到控件时返回空句柄，元素失效时返回错误
            unsafe {
                let combo = GetDlgItem(dialog, FILE_NAME_ID);
                let inner = FindWindowExW(combo, ptr::null_mut(), w!("ComboBox"), ptr::null());
                let edit = FindWindowExW(inner, ptr::null_mut(), w!("Edit"), ptr::null());
                if combo.is_null() || inner.is_null() || !owned(edit, self.pid) {
                    return None;
                }
                self.automation
                    .ElementFromHandle(AutomationHwnd(edit))
                    .and_then(|e| {
                        e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    })
                    .ok()
            }
        })?;
        // SAFETY: 字符串在调用期间有效
        unsafe { name.SetValue(&BSTR::from(file)) }.map_err(|_| (Failed, "无法填写文件选择器"))?;
        // SAFETY: 只读取对话框的按钮句柄
        let open = unsafe { GetDlgItem(dialog, IDOK) };
        post(self.pid, open, BM_CLICK, 0, 0)?;
        wait(10, "点击打开后文件选择器没有关闭", || {
            (!owned(dialog, self.pid)).then_some(())
        })?;
        let field = self.field(ADDRESS)?;
        wait(5, "界面没有收到选择的文件", || {
            // SAFETY: 只读取输入框内容
            let value = unsafe { field.CurrentValue() }.ok()?.to_string();
            (!value.is_empty()).then_some(value)
        })
    }

    pub fn activate(&self) -> Check {
        self.click(self.main, UIA_ButtonControlTypeId, "激活", 25)
    }

    /// 等出口和 DNS 查完再打开。检查结果取决于线路，这里只核对出口栏的 IP。
    pub fn launch(&self, profile: &str, exit: std::net::Ipv4Addr) -> Check {
        let chip = wait(
            150,
            "界面未显示已核对的档案和检查结果",
            || {
                self.control(self.main, UIA_ButtonControlTypeId, profile)?;
                self.search(self.main, UIA_ButtonControlTypeId, |v| {
                    ["检查通过", "检查未完成"].contains(&v) || v.ends_with("地区不支持")
                })
            },
        )?;
        // SAFETY: 按控件实际提供的 Invoke 模式执行
        unsafe {
            chip.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .and_then(|invoke| invoke.Invoke())
        }
        .map_err(|_| (Failed, "无法打开检查结果"))?;
        let exit = exit.to_string();
        wait(5, "检查结果里没有已核对的出口", || {
            let text = self.dialog_text("检查结果")?;
            let (_, value) = text.split_once("出口")?.1.split_once("IP")?;
            let address = value
                .split(|c: char| !c.is_ascii_digit() && c != '.')
                .next()?;
            (address == exit).then_some(())
        })?;
        self.press("关闭")?;
        let menu = wait(10, "界面上没有终端菜单", || {
            self.control(self.main, UIA_ButtonControlTypeId, "终端")
        })?;
        // SAFETY: 弹出菜单的按钮提供 ExpandCollapse，没有 Invoke
        unsafe {
            menu.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            )
            .and_then(|menu| menu.Expand())
        }
        .map_err(|_| (Failed, "无法展开终端菜单"))?;
        let terminal = wait(10, "终端菜单里没有 PowerShell", || {
            self.control(self.main, UIA_ListItemControlTypeId, "PowerShell")
        })?;
        select(&terminal)
    }

    pub fn visible(&self, show: bool) -> Check {
        wait(
            6,
            if show {
                "主窗口未恢复"
            } else {
                "主窗口未隐藏"
            },
            || {
                // SAFETY: 检查原句柄和 PID，销毁窗口不算隐藏成功。
                (owned(self.main, self.pid)
                    && (unsafe { IsWindowVisible(self.main) } != 0) == show
                    && (!show || unsafe { IsIconic(self.main) } == 0))
                    .then_some(())
            },
        )
    }

    pub fn hide(&self) -> Check {
        post(self.pid, self.main, WM_CLOSE, 0, 0)?;
        self.visible(false)
    }

    pub fn restore(&self) -> Check {
        self.reveal()?;
        post(
            self.pid,
            self.tray,
            TRAY_CALLBACK,
            0,
            WM_LBUTTONDOWN as isize,
        )?;
        post(self.pid, self.tray, TRAY_CALLBACK, 0, WM_LBUTTONUP as isize)?;
        self.visible(true)
    }

    fn menu_index(&self, menu: HWND, name: &str) -> Option<usize> {
        // SAFETY: 只读取本进程菜单窗口的菜单项，元素可随刷新失效。
        unsafe {
            let root = self
                .automation
                .ElementFromHandle(AutomationHwnd(menu))
                .ok()?;
            let all = self.automation.CreateTrueCondition().ok()?;
            let elements = root.FindAll(TreeScope_Descendants, &all).ok()?;
            (0..elements.Length().ok()?)
                .filter_map(|i| elements.GetElement(i).ok())
                .filter(|e| e.CurrentControlType().ok() == Some(UIA_MenuItemControlTypeId))
                .position(|e| e.CurrentName().is_ok_and(|v| v == name))
        }
    }

    pub fn menu(&self, item: &str) -> Check {
        self.reveal()?;
        post(
            self.pid,
            self.tray,
            TRAY_CALLBACK,
            0,
            WM_RBUTTONDOWN as isize,
        )?;
        post(self.pid, self.tray, TRAY_CALLBACK, 0, WM_RBUTTONUP as isize)?;
        let menu = wait(6, "托盘未弹出系统菜单", || {
            window(self.pid, "#32768")
        })?;
        let index = wait(5, "托盘菜单缺少预期的菜单项", || {
            self.menu_index(menu, item)
        })?;
        post(self.pid, menu, MN_SELECTITEM, index, 0)?;
        post(self.pid, menu, MN_DBLCLK, index, 0)?;
        wait(5, "点击后托盘菜单没有关闭", || {
            (!owned(menu, self.pid)).then_some(())
        })
    }

    /// 弹窗里的全部文字，去掉空白。弹窗没打开时为 None
    fn dialog_text(&self, title: &str) -> Option<String> {
        // SAFETY: 只读取本进程主窗口的可访问性子树，元素可随刷新失效。
        unsafe {
            let root = self
                .automation
                .ElementFromHandle(AutomationHwnd(self.main))
                .ok()?;
            let all = self.automation.CreateTrueCondition().ok()?;
            let elements = root.FindAll(TreeScope_Descendants, &all).ok()?;
            (0..elements.Length().ok()?)
                .filter_map(|i| elements.GetElement(i).ok())
                // 弹窗用标题作 aria-label，标题本身是文字
                .filter(|e| {
                    e.CurrentControlType().ok() != Some(UIA_TextControlTypeId)
                        && e.CurrentName().is_ok_and(|v| v == title)
                })
                .find_map(|dialog| {
                    let inner = dialog.FindAll(TreeScope_Descendants, &all).ok()?;
                    let text: String = (0..inner.Length().ok()?)
                        .filter_map(|i| inner.GetElement(i).ok())
                        .filter(|e| e.CurrentControlType().ok() == Some(UIA_TextControlTypeId))
                        .filter_map(|e| e.CurrentName().ok().map(|v| v.to_string()))
                        .collect::<String>()
                        .split_whitespace()
                        .collect();
                    (!text.is_empty()).then_some(text)
                })
        }
    }

    /// 勾上网页里的复选框
    fn check(&self, name: &str) -> Check {
        let element = wait(5, "没有找到复选框", || {
            self.control(self.main, UIA_CheckBoxControlTypeId, name)
        })?;
        // SAFETY: 复选框提供 Toggle 模式，元素失效时返回错误
        let toggle = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        }
        .map_err(|_| (Failed, "无法勾选复选框"))?;
        // SAFETY: 同上
        unsafe { toggle.Toggle() }.map_err(|_| (Failed, "无法勾选复选框"))?;
        wait(3, "复选框没有勾上", || {
            // SAFETY: 只读取状态
            (unsafe { toggle.CurrentToggleState() }.ok()? == ToggleState_On).then_some(())
        })
    }

    /// 从托盘退出。窗口会显示出来，在窗口里确认
    pub fn quit(&self, running: bool, answer: Answer) -> Check {
        self.menu("退出")?;
        self.visible(true)?;
        let text = wait(8, "托盘退出没有弹出确认框", || {
            self.dialog_text(QUIT_TITLE)
        })?;
        let lists = text.contains("PowerShell7等正在运行的内容会全部关闭");
        let quiet = self.control(self.main, UIA_CheckBoxControlTypeId, "不再提醒");
        if lists != running || quiet.is_none() {
            eprintln!("退出确认  {text}");
            return Err((Failed, "退出提示与正在运行的应用不符"));
        }
        match answer {
            Answer::Cancel => {
                self.press("取消")?;
                wait(5, "点击取消后退出确认框没有关闭", || {
                    self.dialog_text(QUIT_TITLE).is_none().then_some(())
                })
            }
            Answer::Quit => self.press("退出"),
            Answer::Quiet => {
                self.check("不再提醒")?;
                self.press("退出")
            }
        }
    }

    /// 勾过“不再提醒”后从托盘退出，不应再确认
    pub fn quit_now(&self) -> Check {
        self.menu("退出")
    }
}
