use crate::config::Device;
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering},
        Arc, Once,
    },
};
use tokio::sync::{watch, Mutex};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{
        GetDC, GetDeviceCaps, GetStockObject, ReleaseDC, DEFAULT_GUI_FONT, LOGPIXELSX,
    },
    System::{Diagnostics::Debug::MessageBeep, LibraryLoader::GetModuleHandleW},
    UI::{
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            GetSystemMetrics, GetWindowLongPtrW, IsDialogMessageW, PostMessageW, PostQuitMessage,
            RegisterClassExW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
            TranslateMessage, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW,
            GWLP_USERDATA, IDCANCEL, IDOK, MB_ICONQUESTION, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
            WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
            WS_EX_DLGMODALFRAME, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
        },
    },
};

#[cfg(test)]
type MockAuthFn = Arc<dyn Fn(&Device, u16, watch::Receiver<bool>) -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub struct AuthQueue {
    gate: Arc<Mutex<()>>,
    #[cfg(test)]
    mock: Option<MockAuthFn>,
}

struct DialogState {
    approved: AtomicBool,
    reject_btn: isize,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn auth_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam & 0xffff) as i32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DialogState;
            if !ptr.is_null() && (id == IDOK || id == IDCANCEL) {
                (*ptr).approved.store(id == IDOK, Ordering::SeqCst);
                DestroyWindow(hwnd);
                return 0;
            }
        }
        WM_CLOSE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DialogState;
            if !ptr.is_null() {
                (*ptr).approved.store(false, Ordering::SeqCst);
            }
            DestroyWindow(hwnd);
            return 0;
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn ensure_class_registered() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let class_name = to_wide("AgyProxyAuthDialogClass");
        let hinst = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(auth_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: (5 + 1) as *mut c_void, // COLOR_WINDOW + 1
            lpszMenuName: null_mut(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
    });
}

fn run_dialog_blocking(
    address: &str,
    remote_port: u16,
    local_port: u16,
    hwnd_slot: Arc<AtomicIsize>,
    cancelled: Arc<AtomicBool>,
) -> bool {
    if cancelled.load(Ordering::SeqCst) {
        return false;
    }
    ensure_class_registered();

    let state = Box::new(DialogState {
        approved: AtomicBool::new(false),
        reject_btn: 0,
    });
    let state_ptr = Box::into_raw(state);

    let result = unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let class_name = to_wide("AgyProxyAuthDialogClass");
        let title = to_wide("AGY Proxy Manager · SSH 代理授权确认");

        let dc = GetDC(null_mut());
        let dpi = if !dc.is_null() {
            let d = GetDeviceCaps(dc, LOGPIXELSX as i32);
            ReleaseDC(null_mut(), dc);
            if d > 0 {
                d
            } else {
                96
            }
        } else {
            96
        };
        let scale = |px: i32| (px * dpi) / 96;

        let width = scale(540);
        let height = scale(296);
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let x = ((screen_w - width) / 2).max(0);
        let y = ((screen_h - height) / 2).max(0);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_DLGMODALFRAME,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            width,
            height,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            drop(Box::from_raw(state_ptr));
            return false;
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        hwnd_slot.store(hwnd as isize, Ordering::SeqCst);

        if cancelled.load(Ordering::SeqCst) {
            hwnd_slot.store(0, Ordering::SeqCst);
            DestroyWindow(hwnd);
            drop(Box::from_raw(state_ptr));
            return false;
        }

        let body_text = format!(
            "Antigravity 正在请求连接 SSH 目标：{address}\r\n\r\n\
            端口映射：远端 127.0.0.1:{remote_port}  →  本机 127.0.0.1:{local_port}\r\n\r\n\
            同意后将在本次会话内建立反向代理隧道并验证登录环境，必要时使用现有 OpenSSH 密钥并备份、更新远端 ~/.bashrc 的 AGY 托管区块。\r\n\
            远端 AGY Server 的下载、升级和重启由 AGY 自身完成；管理器不会自动下载、替换或停止服务。\r\n\r\n\
            关闭此窗口、超时或选择拒绝将阻止本次 SSH 连接。"
        );

        let static_cls = to_wide("STATIC");
        let btn_cls = to_wide("BUTTON");
        let label_w = to_wide(&body_text);
        let allow_w = to_wide("允许本次连接");
        let reject_w = to_wide("拒绝（默认）");

        let label = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            label_w.as_ptr(),
            WS_CHILD | WS_VISIBLE, // SS_LEFT == 0
            scale(20),
            scale(16),
            scale(488),
            scale(186),
            hwnd,
            null_mut(),
            hinst,
            null_mut(),
        );

        let allow_btn = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            allow_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            scale(250),
            scale(214),
            scale(124),
            scale(32),
            hwnd,
            IDOK as isize as *mut c_void,
            hinst,
            null_mut(),
        );

        let reject_btn = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            reject_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            scale(384),
            scale(214),
            scale(124),
            scale(32),
            hwnd,
            IDCANCEL as isize as *mut c_void,
            hinst,
            null_mut(),
        );
        (*state_ptr).reject_btn = reject_btn as isize;

        let font = GetStockObject(DEFAULT_GUI_FONT);
        if !font.is_null() {
            for ctrl in [label, allow_btn, reject_btn] {
                if !ctrl.is_null() {
                    SendMessageW(ctrl, WM_SETFONT, font as usize, 1);
                }
            }
        }

        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        if !reject_btn.is_null() {
            SetFocus(reject_btn);
        }
        MessageBeep(MB_ICONQUESTION);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        hwnd_slot.store(0, Ordering::SeqCst);
        let boxed = Box::from_raw(state_ptr);
        boxed.approved.load(Ordering::SeqCst)
    };
    result
}

async fn wait_cancel(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

impl AuthQueue {
    #[cfg(test)]
    pub fn with_mock<F>(f: F) -> Self
    where
        F: Fn(&Device, u16, watch::Receiver<bool>) -> bool + Send + Sync + 'static,
    {
        Self {
            gate: Arc::new(Mutex::new(())),
            mock: Some(Arc::new(f)),
        }
    }

    /// Prompt the user via a native Win32 dialog that works even when WebView2 is destroyed.
    /// Automatically closes and rejects when `cancel_rx` triggers, is dropped, or times out.
    pub async fn prompt(
        &self,
        device: &Device,
        local_port: u16,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> bool {
        if *cancel_rx.borrow() {
            return false;
        }
        let _guard = tokio::select! {
            biased;
            _ = cancel_rx.changed() => return false,
            guard = self.gate.lock() => guard,
        };
        if *cancel_rx.borrow() {
            return false;
        }

        #[cfg(test)]
        if let Some(ref mock) = self.mock {
            let mock = mock.clone();
            let dev = device.clone();
            let cancel_clone = cancel_rx.clone();
            let join = tokio::task::spawn_blocking(move || mock(&dev, local_port, cancel_clone));
            let mut cancel_watch = cancel_rx.clone();
            let approved = tokio::select! {
                biased;
                _ = wait_cancel(&mut cancel_watch) => false,
                res = join => res.unwrap_or(false),
            };
            return approved && !*cancel_rx.borrow();
        }

        let address = device.key().address();
        let remote_port = device.remote_proxy_port;
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let slot_for_drop = hwnd_slot.clone();
        let cancelled_for_drop = cancelled.clone();

        struct DialogCancelGuard {
            hwnd_slot: Arc<AtomicIsize>,
            cancelled: Arc<AtomicBool>,
        }
        impl Drop for DialogCancelGuard {
            fn drop(&mut self) {
                self.cancelled.store(true, Ordering::SeqCst);
                let h = self.hwnd_slot.load(Ordering::SeqCst);
                if h != 0 {
                    unsafe {
                        PostMessageW(h as HWND, WM_CLOSE, 0, 0);
                    }
                }
            }
        }
        let _drop_guard = DialogCancelGuard {
            hwnd_slot: slot_for_drop,
            cancelled: cancelled_for_drop,
        };

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();
        let hwnd_for_thread = hwnd_slot.clone();
        let cancelled_for_thread = cancelled.clone();
        let spawned = std::thread::Builder::new()
            .name("agy-auth-dialog".into())
            .spawn(move || {
                let ok = run_dialog_blocking(
                    &address,
                    remote_port,
                    local_port,
                    hwnd_for_thread,
                    cancelled_for_thread,
                );
                let _ = done_tx.send(ok);
            });
        if spawned.is_err() {
            return false;
        }

        let mut cancel_watch = cancel_rx.clone();
        let mut done_rx = done_rx;
        let approved = tokio::select! {
            biased;
            _ = wait_cancel(&mut cancel_watch) => {
                cancelled.store(true, Ordering::SeqCst);
                let h = hwnd_slot.load(Ordering::SeqCst);
                if h != 0 {
                    unsafe {
                        PostMessageW(h as HWND, WM_CLOSE, 0, 0);
                    }
                }
                // Give the dialog thread a bounded moment to exit so the serial queue does
                // not open another modal dialog over a closing one; never wait indefinitely.
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    &mut done_rx,
                ).await;
                false
            }
            res = &mut done_rx => res.unwrap_or(false),
        };
        approved && !*cancel_rx.borrow()
    }
}
