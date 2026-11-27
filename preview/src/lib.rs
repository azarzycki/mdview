//! mdview's preview handler: the COM class Explorer loads (inside `prevhost.exe`) to
//! show a Markdown file in its preview pane. It renders with the same code as the
//! mdview window, in a WebView2 placed in the pane; there is no edit mode here.

#![allow(non_snake_case)]

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use mdview::{ORIGIN, document, install};
use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER, HWND, RECT,
    S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Ole::{
    IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithFile_Impl};
use windows::Win32::UI::Shell::{IPreviewHandler, IPreviewHandler_Impl, IPreviewHandlerFrame};
use windows::Win32::UI::WindowsAndMessaging::MSG;
use windows::core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result, implement};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::http::Response;
use wry::{NewWindowResponse, Rect, WebContext, WebView, WebViewBuilder};

const CLSID: GUID = GUID::from_u128(install::PREVIEW_CLSID_VALUE);

/// Live COM objects, so the host knows when the DLL may be unloaded.
static OBJECTS: AtomicUsize = AtomicUsize::new(0);

// Not agile: the web view belongs to one thread, so COM must bring every call to the
// single-threaded apartment the preview was created in (the DLL registers as "Apartment").
// The macro's default would let the host call in from any thread, and WebView2 then fails.
#[implement(IPreviewHandler, IInitializeWithFile, IObjectWithSite, IOleWindow, Agile = false)]
struct Preview {
    file: RefCell<Option<PathBuf>>,
    parent: Cell<HWND>,
    area: Cell<RECT>,
    site: RefCell<Option<IUnknown>>,
    view: RefCell<Option<WebView>>,
}

impl Preview {
    fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self {
            file: RefCell::new(None),
            parent: Cell::new(HWND::default()),
            area: Cell::new(RECT::default()),
            site: RefCell::new(None),
            view: RefCell::new(None),
        }
    }

    fn bounds(&self) -> Rect {
        let r = self.area.get();
        Rect {
            position: PhysicalPosition::new(r.left, r.top).into(),
            size: PhysicalSize::new((r.right - r.left).max(0), (r.bottom - r.top).max(0)).into(),
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The pane's window, in the form wry asks for.
struct Pane(HWND);

impl HasWindowHandle for Pane {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0.0 as isize).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
        // The host keeps the pane's window alive until it calls Unload.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

/// The preview host runs at low integrity and may only write under `LocalLow`.
fn data_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join(r"AppData\LocalLow\mdview"))
        .unwrap_or_else(std::env::temp_dir)
}

/// Notes a failure in `preview.log` beside the browser data; there is nowhere else to
/// report it from inside Explorer's preview host.
fn log(text: &str) {
    use std::io::Write;
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let file = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("preview.log"));
    if let Ok(mut file) = file {
        let _ = writeln!(file, "{text}");
    }
}

fn dark_mode() -> bool {
    windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_u32("AppsUseLightTheme"))
        .is_ok_and(|light| light == 0)
}

impl IInitializeWithFile_Impl for Preview_Impl {
    fn Initialize(&self, path: &PCWSTR, _mode: u32) -> Result<()> {
        let path = unsafe { path.to_string() }.map_err(|_| Error::from_hresult(E_FAIL))?;
        *self.file.borrow_mut() = Some(PathBuf::from(path));
        Ok(())
    }
}

impl IPreviewHandler_Impl for Preview_Impl {
    fn SetWindow(&self, hwnd: HWND, area: *const RECT) -> Result<()> {
        self.parent.set(hwnd);
        self.SetRect(area)
    }

    fn SetRect(&self, area: *const RECT) -> Result<()> {
        if let Some(area) = unsafe { area.as_ref() } {
            self.area.set(*area);
            if let Some(view) = self.view.borrow().as_ref() {
                let _ = view.set_bounds(self.bounds());
            }
        }
        Ok(())
    }

    fn DoPreview(&self) -> Result<()> {
        if self.view.borrow().is_some() {
            return Ok(());
        }
        let file = self.file.borrow().clone();
        let background = if dark_mode() { (13, 17, 23, 255) } else { (255, 255, 255, 255) };
        let mut context = WebContext::new(Some(data_dir()));
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_bounds(self.bounds())
            .with_background_color(background)
            .with_custom_protocol("mdview".into(), move |_, request| {
                let (status, mime, body) =
                    document::serve(file.as_deref(), request.uri().path(), false);
                Response::builder()
                    .status(status)
                    .header("Content-Type", mime)
                    .header("Cache-Control", "no-store")
                    .body(Cow::Owned(body))
                    .unwrap()
            })
            // A preview stays on its document: no navigation, no new windows.
            .with_navigation_handler(|url| url == ORIGIN)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_url("mdview://localhost/")
            .build_as_child(&Pane(self.parent.get()))
            .map_err(|err| {
                log(&format!("cannot create the web view: {err}"));
                Error::new(E_FAIL, err.to_string())
            })?;
        *self.view.borrow_mut() = Some(view);
        Ok(())
    }

    fn Unload(&self) -> Result<()> {
        self.view.borrow_mut().take();
        self.file.borrow_mut().take();
        Ok(())
    }

    fn SetFocus(&self) -> Result<()> {
        if let Some(view) = self.view.borrow().as_ref() {
            let _ = view.focus();
        }
        Ok(())
    }

    fn QueryFocus(&self) -> Result<HWND> {
        Ok(unsafe { GetFocus() })
    }

    fn TranslateAccelerator(&self, message: *const MSG) -> Result<()> {
        // Let the host have keys the preview does not use (Tab, its own shortcuts).
        let frame = self.site.borrow().as_ref().and_then(|s| s.cast::<IPreviewHandlerFrame>().ok());
        match frame {
            Some(frame) => unsafe { frame.TranslateAccelerator(message) },
            None => Err(Error::from_hresult(S_FALSE)),
        }
    }
}

impl IObjectWithSite_Impl for Preview_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        *self.site.borrow_mut() = site.cloned();
        Ok(())
    }

    fn GetSite(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        match self.site.borrow().as_ref() {
            Some(site) => unsafe { site.query(iid, out).ok() },
            None => {
                unsafe { *out = std::ptr::null_mut() };
                Err(Error::from_hresult(E_FAIL))
            }
        }
    }
}

impl IOleWindow_Impl for Preview_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.parent.get())
    }

    fn ContextSensitiveHelp(&self, _enter: BOOL) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        unsafe { *out = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
        }
        let preview: IUnknown = Preview::new().into();
        unsafe { preview.query(iid, out).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            OBJECTS.fetch_add(1, Ordering::SeqCst);
        } else {
            OBJECTS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// COM entry point: hands out the class factory for the preview handler.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if clsid.is_null() || iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = std::ptr::null_mut();
        if *clsid != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IUnknown = Factory.into();
        factory.query(iid, out)
    }
}

/// COM entry point: the DLL may go once no preview is alive.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::SeqCst) == 0 { S_OK } else { S_FALSE }
}
