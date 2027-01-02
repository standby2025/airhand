//! 系统 ConPTY 有的版本会吞掉 OSC 10/11 查询和全屏程序启动时的鼠标模式。
//! 优先用可选的 Microsoft.Windows.Console.ConPTY。HPCON 的创建、调整和关闭不能混用两套 API。

use std::path::Path;

use anyhow::{Context, Result};
use tracing::{info, warn};
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{HRESULT, Owned, PCWSTR, s};

use crate::runtime::user_process::wide;

// Microsoft.Windows.Console.ConPTY 的 inc/conpty.h
type Proc = unsafe extern "system" fn() -> isize;
type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
type Resize = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type Close = unsafe extern "system" fn(HPCON);

struct Bundled {
    // 函数指针只在 DLL 加载期间有效。最后一个终端关闭后才会卸载。
    _module: Owned<HMODULE>,
    resize: Resize,
    close: Close,
}

pub(super) struct Console {
    pub(super) handle: HPCON,
    bundled: Option<Bundled>,
}

// HPCON 和 LoadLibraryEx 的模块引用都可以跨线程使用；调整大小和关闭由 Control 的锁串行化。
unsafe impl Send for Console {}

impl Console {
    pub(super) fn new(
        dir: Option<&Path>,
        size: COORD,
        input: HANDLE,
        output: HANDLE,
    ) -> windows::core::Result<Self> {
        if let Some(dir) = dir.filter(|dir| dir.join("conpty.dll").is_file()) {
            match Self::bundled(dir, size, input, output) {
                Ok(console) => return Ok(console),
                Err(e) => warn!(error = %format_args!("{e:#}"), "using system ConPTY"),
            }
        }
        Ok(Self {
            handle: unsafe { CreatePseudoConsole(size, input, output, 0)? },
            bundled: None,
        })
    }

    fn bundled(dir: &Path, size: COORD, input: HANDLE, output: HANDLE) -> Result<Self> {
        let version = crate::windows_components::conpty_version(dir)?.context("missing ConPTY")?;
        let path = wide(dir.join("conpty.dll"));
        // SAFETY: 按 conpty.h 的原型解析全部入口，再创建句柄。任何一步失败都释放模块引用。
        unsafe {
            let module = Owned::new(LoadLibraryExW(
                PCWSTR(path.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )?);
            let create = GetProcAddress(*module, s!("ConptyCreatePseudoConsole"))
                .context("ConptyCreatePseudoConsole")?;
            let resize = GetProcAddress(*module, s!("ConptyResizePseudoConsole"))
                .context("ConptyResizePseudoConsole")?;
            let close = GetProcAddress(*module, s!("ConptyClosePseudoConsole"))
                .context("ConptyClosePseudoConsole")?;
            let create = std::mem::transmute::<Proc, Create>(create);
            let mut handle = HPCON::default();
            create(size, input, output, 0, &mut handle).ok()?;
            info!(version, "using optional ConPTY");
            Ok(Self {
                handle,
                bundled: Some(Bundled {
                    _module: module,
                    resize: std::mem::transmute::<Proc, Resize>(resize),
                    close: std::mem::transmute::<Proc, Close>(close),
                }),
            })
        }
    }

    pub(super) fn resize(&self, size: COORD) -> windows::core::Result<()> {
        unsafe {
            match &self.bundled {
                Some(api) => (api.resize)(self.handle, size).ok(),
                None => ResizePseudoConsole(self.handle, size),
            }
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        unsafe {
            match &self.bundled {
                Some(api) => (api.close)(self.handle),
                None => ClosePseudoConsole(self.handle),
            }
        }
    }
}
