//! 受管浏览器的窗口：唤起和正常关闭。

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput},
    UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, SMTO_ABORTIFHUNG,
        SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, WM_CLOSE, WM_ENDSESSION,
        WM_QUERYENDSESSION,
    },
};

/// Edge 和 Chrome 主窗口的类名
const BROWSER_CLASS: &str = "Chrome_WidgetWin_1";

/// 这些进程的主窗口，最前面的在前。最小化的也算可见，挂在别的窗口下的弹窗不算
fn windows(pids: &[u32]) -> Vec<HWND> {
    let mut found = visible(pids);
    // SAFETY: 只查询窗口的归属
    found.retain(|hwnd| unsafe { GetWindow(*hwnd, GW_OWNER) }.is_null());
    found
}

/// 这些进程的全部可见窗口，包括弹窗
fn visible(pids: &[u32]) -> Vec<HWND> {
    let mut found = all(pids);
    // SAFETY: 只查询窗口的状态
    found.retain(|hwnd| unsafe { IsWindowVisible(*hwnd) } != 0);
    found
}

/// 这些进程的全部窗口，包括看不见的
fn all(pids: &[u32]) -> Vec<HWND> {
    struct Search<'a> {
        pids: &'a [u32],
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: data 指向调用方的 Search，只在枚举期间使用
        let search = unsafe { &mut *(data as *mut Search) };
        let mut pid = 0;
        // SAFETY: 只查询窗口的归属和状态
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if search.pids.contains(&pid) {
                search.found.push(hwnd);
            }
        }
        1
    }
    let mut search = Search {
        pids,
        found: vec![],
    };
    // SAFETY: 回调只在本次调用期间使用 search
    unsafe { EnumWindows(Some(each), &raw mut search as LPARAM) };
    search.found
}

fn is_browser(hwnd: HWND) -> bool {
    let mut buffer = [0u16; 64];
    // SAFETY: 缓冲区长度如实传入
    let len = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..len.max(0) as usize]) == BROWSER_CLASS
}

/// 这些进程有没有看得见的窗口
pub fn shown(pids: &[u32]) -> bool {
    !pids.is_empty() && !visible(pids).is_empty()
}

/// 有没有开着的浏览器窗口
pub fn open(pids: &[u32]) -> bool {
    windows(pids).into_iter().any(is_browser)
}

/// 把最近用过的窗口带到前面
pub fn focus(pids: &[u32]) -> bool {
    let Some(hwnd) = windows(pids).into_iter().find(|hwnd| is_browser(*hwnd)) else {
        return false;
    };
    // SAFETY: 只改窗口的显示和前后
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
    true
}

/// 用户正在用的窗口属于哪个进程，没有时是 0
pub fn front() -> u32 {
    let mut pid = 0;
    // SAFETY: 只查询窗口的归属，没有前台窗口时不会写入
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid
}

/// 在别的程序前面时也把窗口带到最前。后台程序直接 [`focus`] 会被 Windows 拦下，只闪任务栏图标；
/// 刚发过输入的程序不受这个限制，所以先发一个什么也不做的鼠标事件
pub fn take_front(pids: &[u32]) {
    let nothing = INPUT {
        r#type: INPUT_MOUSE,
        ..Default::default()
    };
    // SAFETY: 结构体有效，长度如实传入。全零的鼠标事件不移动也不点击
    unsafe { SendInput(1, &nothing, size_of::<INPUT>() as i32) };
    focus(pids);
}

/// Edge 每次启动都提示关闭开发者模式的扩展，自带的 WebRTC 扩展也算。点了「关闭扩展」防护就失效
/// 标题跟随菜单语言，从 159 版 Edge 里逐个语言读出来的，覆盖 `locale.rs` 的全部地区
const NOTICES: &[&str] = &[
    "Bővítmények kikapcsolása fejlesztői módban",
    "Deaktiver utvidelser i utviklermodus",
    "Desabilitar extensões no modo do desenvolvedor",
    "Desactivar extensiones en modo para desarrolladores",
    "Desactivar las extensiones en el modo para desarrolladores",
    "Desativar extensões no modo de programador",
    "Dezactivați extensiile în modul pentru dezvoltatori",
    "Disattiva le estensioni in modalità sviluppatore",
    "Désactiver les extensions en mode développeur",
    "Erweiterungen im Entwicklermodus deaktivieren",
    "Geliştirici modunda uzantıları devre dışı bırak",
    "Inaktivera tillägg i utvecklarläge",
    "Isključi proširenja u načinu rada za razvojne inženjere",
    "Izklopi razširitve v načinu za razvijalce",
    "Izslēgt paplašinājumus izstrādātāja režīmā",
    "Laienduste väljalülitamine arendusrežiimis",
    "Matikan sambungan dalam mod pembangun",
    "Nonaktifkan ekstensi dalam mode pengembang",
    "Plėtinių išjungimas programų kūrėjo režime",
    "Poista laajennukset käytöstä kehittäjätilassa",
    "Slå udvidelser fra i udviklertilstand",
    "Turn off extensions in developer mode",
    "Tắt tiện ích bổ sung trong chế độ nhà phát triển",
    "Uitbreidingen in de ontwikkelaarsmodus uitschakelen",
    "Vypnout rozšíření v režimu vývojáře",
    "Vypnúť rozšírenia v režime vývojára",
    "Wyłączenie rozszerzeń w trybie programisty",
    "Απενεργοποίηση επεκτάσεων σε λειτουργία προγραμματιστή",
    "Вимкнення розширень у режимі розробника",
    "Изключване на разширенията в режим за разработчици",
    "Искључите проширења у режиму за пројектанте",
    "Отключение расширений в режиме разработчика",
    "בטל את ההרחבות במצב מפתח",
    "إيقاف تشغيل الملحقات في وضع المطور",
    "ปิดใช้งานส่วนขยายในโหมดนักพัฒนา",
    "关闭开发人员模式下的扩展",
    "在開發人員模式中關閉擴充功能",
    "開発者モードで拡張機能を無効にする",
    "개발자 모드에서 확장 사용 해제",
];

/// 替用户关掉这个提示，相当于点它的 ×，扩展保留。返回有没有找到
pub fn dismiss_notice(pids: &[u32]) -> bool {
    let notice = visible(pids).into_iter().find(|hwnd| {
        let mut buffer = [0u16; 128];
        // SAFETY: 缓冲区长度如实传入
        let len = unsafe { GetWindowTextW(*hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        let title = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);
        // 从右往左写的语言，标题两头带方向标记
        NOTICES.iter().any(|notice| title.contains(notice))
    });
    if let Some(hwnd) = notice {
        // SAFETY: 只投递消息
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
    notice.is_some()
}

/// 请每个窗口自己关闭，和用户点 × 一样。每个窗口只请一次：
/// 重复发会把刚弹出的保存确认框也关掉
pub fn close(pids: &[u32]) {
    for hwnd in windows(pids) {
        // SAFETY: 只投递消息，不等对方处理
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

/// 请程序自己退出，和注销 Windows 时一样。ChatGPT 点 × 只是收到托盘，不会退出
pub fn quit(pids: &[u32]) {
    /// ENDSESSION_CLOSEAPP：只是关这个程序，不是真的要注销
    const CLOSE_APP: isize = 1;
    for hwnd in all(pids) {
        let mut answer = 0;
        // SAFETY: 不带指针，窗口不响应时一秒后放弃
        unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_QUERYENDSESSION,
                0,
                CLOSE_APP,
                SMTO_ABORTIFHUNG,
                1000,
                &mut answer,
            );
            PostMessageW(hwnd, WM_ENDSESSION, 1, CLOSE_APP);
        }
    }
}
