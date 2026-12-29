//! 右下角的弹窗。只在弹着的时候有这个窗口，不抢焦点，不进任务栏。样子在 `notice.css`。

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tauri::{AppHandle, Emitter as _, Manager as _, State, WebviewUrl, WebviewWindowBuilder};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{
            QUNS_APP, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
            SHQueryUserNotificationState,
        },
        WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetCursorPos, GetForegroundWindow,
            GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IsIconic, IsWindowVisible, IsZoomed,
            SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
            SystemParametersInfoW, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
            WS_EX_TRANSPARENT,
        },
    },
};

use crate::{
    app::{Core, lock},
    notice::{Card, Page, Screen},
};

const LABEL: &str = "notice";
/// 卡片的大小、离屏幕边的距离，和四周留给阴影的地方。都是 4 的倍数，缩放后才落在整像素上
const CARD: (i32, i32) = (320, 76);
const EDGE: i32 = 16;
const SHADOW: i32 = 48;
/// 收起的动画，和 `notice.css` 一致
const LEAVE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Place {
    window: Option<isize>,
    /// 屏幕上能用的地方和缩放。变了要重新摆
    at: Option<((i32, i32), u32)>,
}

pub struct Popup {
    app: AppHandle,
    /// 主窗口
    main: isize,
    /// 和主窗口一样。两个窗口共用一份浏览器数据，参数不同就打不开
    args: String,
    place: Mutex<Place>,
    /// 鼠标点在阴影上时穿过去
    through: AtomicBool,
}

impl Popup {
    pub fn new(app: &AppHandle, args: String) -> tauri::Result<Arc<Self>> {
        let main = app
            .get_webview_window("main")
            .ok_or(tauri::Error::WindowNotFound)?;
        Ok(Arc::new(Self {
            app: app.clone(),
            main: main.hwnd()?.0 as isize,
            args,
            place: Mutex::default(),
            through: AtomicBool::new(false),
        }))
    }

    fn open(&self) -> tauri::Result<()> {
        let end = Instant::now() + Duration::from_secs(1);
        // 上一个还没关完时，同名的打不开
        while self.app.get_webview_window(LABEL).is_some() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        let window =
            WebviewWindowBuilder::new(&self.app, LABEL, WebviewUrl::App("notice.html".into()))
                // 界面验收按标题找主窗口，不能和它一样
                .title("IOSwitch 提示")
                .additional_browser_args(&self.args)
                .decorations(false)
                .shadow(false)
                .transparent(true)
                .resizable(false)
                .skip_taskbar(true)
                .always_on_top(true)
                .focused(false)
                .focusable(false)
                .visible(false)
                .build()?;
        let hwnd = window.hwnd()?.0 as HWND;
        // 不出现在任务栏和 Alt+Tab 里
        add_style(hwnd, WS_EX_APPWINDOW, false);
        add_style(hwnd, WS_EX_TOOLWINDOW, true);
        self.through.store(false, Ordering::Relaxed);
        *lock(&self.place) = Place {
            window: Some(hwnd as isize),
            at: None,
        };
        Ok(())
    }

    /// 摆到右下角并显示。窗口本来是透明的，这时还没画卡片
    fn reveal(&self) {
        let mut place = lock(&self.place);
        let Some(window) = place.window.map(|window| window as HWND) else {
            return;
        };
        let Some(area) = work_area() else {
            return;
        };
        // 第一次先挪过去，才知道那块屏幕的缩放
        for _ in 0..2 {
            // SAFETY: 窗口失效时返回 0
            let dpi = unsafe { GetDpiForWindow(window) };
            let at = ((area.right, area.bottom), dpi);
            if dpi == 0 || place.at == Some(at) {
                break;
            }
            let size = |length: i32| length * dpi as i32 / 96;
            let (width, height) = (size(CARD.0 + EDGE + SHADOW), size(CARD.1 + EDGE + SHADOW));
            // SAFETY: 只移动自己的窗口，不激活
            unsafe {
                SetWindowPos(
                    window,
                    HWND_TOPMOST,
                    area.right - width,
                    area.bottom - height,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            place.at = Some(at);
        }
    }
}

impl Screen for Arc<Popup> {
    fn watching(&self) -> bool {
        let main = self.main as HWND;
        // SAFETY: 只查询窗口的状态，失效的窗口返回 0
        unsafe { IsWindowVisible(main) != 0 && IsIconic(main) == 0 }
    }

    fn busy(&self) -> bool {
        // 界面验收在单独的桌面里跑，用户自己正在全屏时也要弹
        !cfg!(feature = "desktop-e2e") && full_screen()
    }

    fn hovered(&self) -> bool {
        self.reveal_moved();
        let Some(window) = lock(&self.place).window.map(|window| window as HWND) else {
            return false;
        };
        let (mut rect, mut point) = (RECT::default(), POINT::default());
        // SAFETY: 输出指针有效，窗口失效时返回 0
        let found =
            unsafe { GetWindowRect(window, &mut rect) != 0 && GetCursorPos(&mut point) != 0 };
        // SAFETY: 窗口失效时返回 0
        let dpi = unsafe { GetDpiForWindow(window) } as i32;
        if !found || dpi == 0 {
            return false;
        }
        let edge = EDGE * dpi / 96;
        let shadow = SHADOW * dpi / 96;
        let inside = |left, top, right, bottom| {
            (left..right).contains(&point.x) && (top..bottom).contains(&point.y)
        };
        let card = inside(
            rect.left + shadow,
            rect.top + shadow,
            rect.right - edge,
            rect.bottom - edge,
        );
        let through = !card && inside(rect.left, rect.top, rect.right, rect.bottom);
        if self.through.swap(through, Ordering::Relaxed) != through {
            add_style(window, WS_EX_TRANSPARENT | WS_EX_LAYERED, through);
        }
        card
    }

    fn show(&self, card: &Card) {
        let open = lock(&self.place).window.is_some();
        let done = match open {
            // 已经弹着，让它换成新的
            true => self.app.emit_to(LABEL, "notice", ()),
            false => self.open(),
        };
        if done.is_err() {
            // 弹不出来也要让用户知道
            self.go(card.notice.page());
        }
    }

    fn hide(&self) {
        lock(&self.place).window = None;
        let Some(window) = self.app.get_webview_window(LABEL) else {
            return;
        };
        let _ = self.app.emit_to(LABEL, "leave", ());
        thread::sleep(LEAVE);
        let _ = window.destroy();
    }

    fn go(&self, page: Page) {
        self.app.state::<Arc<Core>>().show();
        let _ = self.app.emit_to("main", "go", page);
    }
}

impl Popup {
    /// 任务栏挪了位置、拔了显示器，跟着重新摆。严重的会一直留着，不能留在看不见的地方
    fn reveal_moved(&self) {
        if lock(&self.place).at.is_some() {
            self.reveal();
        }
    }
}

fn add_style(window: HWND, style: u32, on: bool) {
    // SAFETY: 只改自己窗口的样式，窗口失效时没有效果
    unsafe {
        let old = GetWindowLongPtrW(window, GWL_EXSTYLE);
        let new = match on {
            true => old | style as isize,
            false => old & !(style as isize),
        };
        SetWindowLongPtrW(window, GWL_EXSTYLE, new);
    }
}

/// 主屏幕去掉任务栏的部分
fn work_area() -> Option<RECT> {
    let mut area = RECT::default();
    // SAFETY: 缓冲区是一个 RECT
    let found = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    (found != 0).then_some(area)
}

/// 别的程序全屏，或者锁屏、屏保。系统说的「忙」不能直接用：有的显卡浮层一直开着，它就一直是忙
fn full_screen() -> bool {
    let mut state = 0;
    // SAFETY: 输出指针有效
    let known = unsafe { SHQueryUserNotificationState(&mut state) } == 0;
    let states = [
        QUNS_NOT_PRESENT,
        QUNS_RUNNING_D3D_FULL_SCREEN,
        QUNS_PRESENTATION_MODE,
        QUNS_APP,
    ];
    known && states.contains(&state) || covers()
}

/// 正在用的窗口盖住了整个屏幕，连任务栏也盖住
fn covers() -> bool {
    // SAFETY: 都只查询窗口和屏幕，输出指针有效，大小如实传入
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() || IsWindowVisible(window) == 0 {
            return false;
        }
        let mut class = [0u16; 32];
        let len = GetClassNameW(window, class.as_mut_ptr(), class.len() as i32);
        let class = String::from_utf16_lossy(&class[..len.max(0) as usize]);
        // 桌面自己。任务视图和开始菜单一会儿就没了，也不算
        if ["Progman", "WorkerW", "Windows.UI.Core.CoreWindow"].contains(&&*class) {
            return false;
        }
        // 任务栏自动隐藏时，最大化的窗口也占满屏幕，但还有标题栏
        let caption = GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION;
        if IsZoomed(window) != 0 && caption {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut rect = RECT::default();
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &mut info) == 0 || GetWindowRect(window, &mut rect) == 0 {
            return false;
        }
        let all = info.rcMonitor;
        rect.left <= all.left
            && rect.top <= all.top
            && rect.right >= all.right
            && rect.bottom >= all.bottom
    }
}

/// 弹窗的页面准备好了，或者要换成新的一条。先显示窗口再画，动画才看得到
#[tauri::command]
pub async fn notice_ready(
    core: State<'_, Arc<Core>>,
    popup: State<'_, Arc<Popup>>,
) -> Result<Option<Card>, String> {
    popup.reveal();
    Ok(core.notice_ready())
}

#[tauri::command]
pub fn open_notice(core: State<'_, Arc<Core>>, id: u64) {
    core.open_notice(id);
}

#[tauri::command]
pub fn close_notice(core: State<'_, Arc<Core>>, id: u64) {
    core.close_notice(id);
}
