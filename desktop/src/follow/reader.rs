//! Opens a comic on the site of its publisher and follows the browser window
//! that shows it, so that the reader does not have to choose it from a list.
//! The browser is the reader's own; nothing in it is read or changed.

use super::*;
use std::{path::Path, ptr};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT},
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::{
            Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW},
            WindowsAndMessaging::{
                EnumChildWindows, GA_ROOTOWNER, GW_OWNER, GetAncestor, GetClassNameW,
                GetForegroundWindow, GetWindow, GetWindowRect, IsWindowVisible,
            },
        },
    },
    core::BOOL,
};

/// How often the windows are looked at, and for how long.
const LOOK: Duration = Duration::from_millis(250);
const PATIENCE: Duration = Duration::from_secs(30);
/// A browser that opened the page behind other windows is taken after this.
const SETTLED: Duration = Duration::from_secs(2);

/// The languages the companion can read.
pub(super) fn language(code: &str) -> Option<&'static str> {
    let main = code.split('-').next()?;
    ["ja", "ko", "zh", "en"]
        .into_iter()
        .find(|known| *known == main)
}

/// A window as far as it matters here, front first in a list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Seen {
    pub id: u32,
    pub title: String,
    pub program: String,
}

fn text_of(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0);
    String::from_utf16_lossy(&units[..end.unwrap_or(units.len())])
}

/// "chrome.exe" of a path, for comparing.
fn program(path: &str) -> String {
    let name = Path::new(path).file_name().unwrap_or_default();
    name.to_string_lossy().to_lowercase()
}

/// The program that opens web addresses, when Windows names one.
pub(super) fn browser() -> Option<String> {
    let scheme: Vec<u16> = "https\0".encode_utf16().collect();
    let mut path = [0_u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the scheme ends with a zero, and `length` is the size of `path`,
    // which both outlive this call.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            scheme.as_ptr(),
            ptr::null(),
            path.as_mut_ptr(),
            &mut length,
        )
    };
    let name = program(&text_of(&path));
    (result == 0 && !name.is_empty()).then_some(name)
}

fn program_of(pid: u32) -> Option<String> {
    let mut path = [0_u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the handle is checked before use and closed once; `length` is the
    // size of `path`.
    let named = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let named = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length);
        CloseHandle(process);
        named
    };
    (named != 0).then(|| program(&text_of(&path)))
}

/// Whether the window belongs to another one, as the bubble does in which a
/// browser offers to restore its pages.
fn is_owned(id: u32) -> bool {
    // SAFETY: takes any value and answers null for a window that is gone.
    !unsafe { GetWindow(id as usize as _, GW_OWNER) }.is_null()
}

/// The window in front, or the one that owns it.
fn front() -> u32 {
    // SAFETY: neither call keeps anything, and both take a null window.
    unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) as usize as u32 }
}

/// Visible windows of the browser, front first, without its bubbles and dialogs.
pub(super) fn windows_of(browser: &str) -> Vec<Seen> {
    let own = std::process::id();
    let all = Window::all().unwrap_or_default();
    all.iter()
        .filter(|w| !w.is_minimized().unwrap_or(true) && w.width().unwrap_or(0) >= 200)
        .filter_map(|w| {
            let pid = w.pid().ok().filter(|pid| *pid != own)?;
            let title = w.title().ok().filter(|title| !title.trim().is_empty())?;
            let program = program_of(pid).filter(|name| name == browser)?;
            let id = w.id().ok().filter(|id| !is_owned(*id))?;
            Some(Seen { id, title, program })
        })
        .collect()
}

/// The window that shows the page just opened: the one the browser brought to
/// the front, or after a while one that is new or shows something else.
pub(super) fn pick(before: &[Seen], now: &[Seen], front: u32, settled: bool) -> Option<u32> {
    let changed = |seen: &&Seen| !before.contains(seen);
    let found = now
        .iter()
        .find(|seen| seen.id == front)
        .or_else(|| now.iter().find(changed).filter(|_| settled));
    found.map(|seen| seen.id)
}

/// The part of a Chromium window that shows the page, without tabs and address
/// bar, on the screen. None for other programs.
pub(super) fn page_of(window: u32) -> Option<RECT> {
    unsafe extern "system" fn look(child: HWND, found: LPARAM) -> BOOL {
        let mut class = [0_u16; 64];
        let mut rect = RECT::default();
        // SAFETY: `found` is the address of the Option below, which outlives the
        // enumeration; the buffers are as large as stated.
        unsafe {
            GetClassNameW(child, class.as_mut_ptr(), class.len() as i32);
            if text_of(&class) == "Chrome_RenderWidgetHostHWND"
                && IsWindowVisible(child) != 0
                && GetWindowRect(child, &mut rect) != 0
            {
                let size = |r: &RECT| i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
                let found = &mut *(found as *mut Option<RECT>);
                if found.as_ref().is_none_or(|other| size(&rect) > size(other)) {
                    *found = Some(rect);
                }
            }
        }
        1
    }
    let mut found: Option<RECT> = None;
    // SAFETY: the callback only runs during this call and gets a valid address.
    unsafe {
        EnumChildWindows(window as usize as _, Some(look), &raw mut found as LPARAM);
    }
    found
}

impl Follower {
    /// Opens the address and follows the window it appears in. When none is
    /// found the companion asks the reader to choose.
    pub(super) fn read(
        self: &Arc<Self>,
        language: &'static str,
        vietnamese: bool,
        browser: Option<String>,
        open: impl FnOnce(),
    ) -> Result<(), (u16, String)> {
        let mut state = self.lock();
        if state.scan.is_some() || state.chapter.is_some() {
            return refuse(409, "Finish or discard the current chapter first");
        }
        let session = self.renew(&mut state);
        drop(state);
        self.mood(|mood| {
            *mood = Mood {
                name: "opening",
                ..Mood::default()
            }
        });
        (self.tell)(News::Call(vietnamese));
        let before = browser.as_deref().map(windows_of).unwrap_or_default();
        open();
        let this = Arc::clone(self);
        thread::spawn(move || {
            let started = Instant::now();
            while let Some(browser) = &browser
                && started.elapsed() < PATIENCE
            {
                thread::sleep(LOOK);
                if this.lock().session != session {
                    return;
                }
                let settled = started.elapsed() >= SETTLED;
                let Some(id) = pick(&before, &windows_of(browser), front(), settled) else {
                    continue;
                };
                let chosen = Chosen {
                    id,
                    title: String::new(),
                    from: (0.0, 0.0),
                    to: (1.0, 1.0),
                    language: Some(language),
                };
                if this.follow(chosen, Options::default()).is_ok() {
                    return;
                }
            }
            let mut state = this.lock();
            if state.session == session {
                this.stop_locked(&mut state, "idle");
                drop(state);
                (this.tell)(News::Call(vietnamese));
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    fn seen(id: u32, title: &str) -> Seen {
        Seen {
            id,
            title: title.into(),
            program: "browser.exe".into(),
        }
    }

    #[test]
    fn the_window_that_shows_the_page_is_taken() {
        let before = [seen(1, "News"), seen(2, "Music")];
        // In front, whatever its title is.
        assert_eq!(pick(&before, &before, 2, false), Some(2));
        // Studio is still in front and nothing has changed.
        assert_eq!(pick(&before, &before, 9, true), None);
        // Opened behind: a new tab, or a new window, once it had time to come up.
        let tab = [seen(1, "News"), seen(2, "Comic")];
        assert_eq!(pick(&before, &tab, 9, false), None);
        assert_eq!(pick(&before, &tab, 9, true), Some(2));
        let window = [seen(3, "Comic"), seen(1, "News"), seen(2, "Music")];
        assert_eq!(pick(&before, &window, 9, true), Some(3));
        assert_eq!(pick(&[], &[], 9, true), None);
    }

    #[test]
    fn only_languages_that_can_be_read_are_accepted() {
        assert_eq!(language("ja"), Some("ja"));
        assert_eq!(language("zh-hk"), Some("zh"));
        assert_eq!(language("en"), Some("en"));
        assert_eq!(language("fr"), None);
        assert_eq!(language(""), None);
    }

    #[test]
    fn programs_are_compared_by_name() {
        assert_eq!(program(r"C:\Program Files\X\Chrome.EXE"), "chrome.exe");
        assert_eq!(program(""), "");
        let own = program_of(std::process::id()).unwrap();
        assert!(own.starts_with("lilyzono"), "{own}");
    }

    #[test]
    fn without_a_browser_the_reader_is_asked() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let follower = Follower::new({
            let calls = Arc::clone(&calls);
            move |news| {
                if let News::Call(vietnamese) = news {
                    calls.lock().unwrap().push(vietnamese);
                }
            }
        });
        let opened = Arc::new(AtomicU32::new(0));
        let count = Arc::clone(&opened);
        follower
            .read("ja", true, None, move || {
                count.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();
        for _ in 0..100 {
            if calls.lock().unwrap().len() == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*calls.lock().unwrap(), [true, true]);
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(follower.mood.lock().unwrap().name, "idle");
    }

    #[test]
    fn only_the_site_of_a_publisher_is_opened() {
        let follower = Follower::new(|_| {});
        for query in [
            "url=https%3A%2F%2Fexample.org%2F1&language=ja&lang=vi",
            "url=https%3A%2F%2Fshonenjumpplus.com%2F1&language=fr&lang=vi",
            "language=ja&lang=vi",
        ] {
            let refused = follower.handle("POST", "/read", query, vec![]);
            assert_eq!(refused.unwrap_err().0, 400, "{query}");
        }
    }

    /// Run it where a window may appear: `LILYZONO_TEST_BROWSER` is a browser
    /// that is not running yet, and `LILYZONO_TEST_PROFILE` an empty folder.
    #[test]
    #[ignore = "opens a browser window"]
    fn a_page_that_was_opened_is_followed() {
        // The app's windows make its process aware of the scale of the screen.
        // SAFETY: a constant, before this process has any window.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let path = std::env::var("LILYZONO_TEST_BROWSER").unwrap();
        let profile = std::env::var("LILYZONO_TEST_PROFILE").unwrap();
        let follower = Follower::new(|_| {});
        let name = program(&path);
        follower
            .read("ko", true, Some(name), move || {
                // Closed by whoever runs this, together with its profile.
                #[expect(clippy::zombie_processes)]
                std::process::Command::new(path)
                    .args(["--no-first-run", "--window-size=900,700"])
                    .arg(format!("--user-data-dir={profile}"))
                    .arg("data:text/html,<title>Comic</title><body style='background:red'>")
                    .spawn()
                    .unwrap();
            })
            .unwrap();
        let session = follower.lock().session;
        let started = Instant::now();
        let step = loop {
            let step = follower.next(session);
            if step["start"].is_number() {
                break step;
            }
            assert!(started.elapsed() < Duration::from_secs(40), "{step}");
        };
        assert_eq!(step["language"], "ko");
        let state = follower.lock();
        let (_, frame) = state.frame.as_ref().unwrap();
        let (w, h) = (frame.width, frame.height);
        println!("followed after {:?}: {w}x{h}", started.elapsed());
        // The page and nothing of the tabs above it. A browser may dim it
        // behind its own first questions.
        for (x, y) in [(w / 2, 4), (8, h / 2), (w - 24, h - 8)] {
            let [red, green, blue, _] = frame.rgba.as_chunks::<4>().0[y * w + x];
            assert!(red > 60 && green < 20 && blue < 20, "{x},{y}");
        }
        drop(state);
        follower.stop("idle");
    }
}
