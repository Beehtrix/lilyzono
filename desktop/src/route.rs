//! What the addresses that work with folders (save.rs, library.rs) share: only
//! Studio may ask, the work runs beside the window's thread, and folders are
//! chosen in a Windows dialog.

use lilyzono_engine::ALLOWED_ORIGINS;
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};
use wry::http::{Request, Response, header};

pub enum Answer {
    Json(Value),
    Bytes(&'static str, Vec<u8>),
}

/// An answer, or a status and the reason.
pub type Reply = Result<Answer, (u16, String)>;

/// Shows the dialog, starting in the given folder. None when nothing was chosen.
pub type Pick = Box<dyn Fn(&Path) -> Option<PathBuf> + Send + Sync>;

pub fn failed(error: io::Error) -> (u16, String) {
    (500, error.to_string())
}

pub fn refuse<T>(why: &str) -> Result<T, (u16, String)> {
    Err((400, why.into()))
}

pub fn query(query: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, value)| value.into_owned())
}

/// The app's window as the owner of the folder dialog.
struct Owner(isize);

impl wry::raw_window_handle::HasWindowHandle for Owner {
    fn window_handle(
        &self,
    ) -> Result<wry::raw_window_handle::WindowHandle<'_>, wry::raw_window_handle::HandleError> {
        use wry::raw_window_handle::{HandleError, Win32WindowHandle, WindowHandle};
        let window = std::num::NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        // SAFETY: the main window lives as long as the app.
        Ok(unsafe { WindowHandle::borrow_raw(Win32WindowHandle::new(window).into()) })
    }
}

impl wry::raw_window_handle::HasDisplayHandle for Owner {
    fn display_handle(
        &self,
    ) -> Result<wry::raw_window_handle::DisplayHandle<'_>, wry::raw_window_handle::HandleError>
    {
        Ok(wry::raw_window_handle::DisplayHandle::windows())
    }
}

/// `window` is the handle of the app's main window.
pub fn folder_dialog(window: isize) -> Pick {
    Box::new(move |start| {
        rfd::FileDialog::new()
            .set_parent(&Owner(window))
            .set_directory(start)
            .pick_folder()
    })
}

/// Answers with `handle(method, path, query, body)`.
pub fn serve(
    request: Request<Vec<u8>>,
    responder: wry::RequestAsyncResponder,
    handle: impl FnOnce(&str, &str, &str, &[u8]) -> Reply + Send + 'static,
) {
    // Disks and dialogs take time; never block the window's thread.
    std::thread::spawn(move || {
        let (parts, body) = request.into_parts();
        let studio = parts
            .headers
            .get(header::ORIGIN)
            .is_some_and(|origin| ALLOWED_ORIGINS.iter().any(|allowed| origin == allowed));
        let reply = if studio {
            handle(
                parts.method.as_str(),
                parts.uri.path(),
                parts.uri.query().unwrap_or_default(),
                &body,
            )
        } else {
            Err((403, "Origin not allowed".into()))
        };
        let (status, kind, body) = match reply {
            Ok(Answer::Json(value)) => (200, "application/json", value.to_string().into_bytes()),
            Ok(Answer::Bytes(kind, bytes)) => (200, kind, bytes),
            Err((status, why)) => (status, "text/plain; charset=utf-8", why.into_bytes()),
        };
        let response = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, kind)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, ALLOWED_ORIGINS[0])
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type")
            .header("Cross-Origin-Resource-Policy", "cross-origin")
            .header(header::CACHE_CONTROL, "no-store")
            .body(body)
            .unwrap_or_else(|_| Response::new(Vec::new()));
        responder.respond(response);
    });
}
