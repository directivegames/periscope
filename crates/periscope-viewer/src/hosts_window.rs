//! The viewer's window when it starts without an address: the hosts it has
//! paired with and the ones on the network, to pick one to connect to.
//!
//! Built with GPUI Kit, like grit. Each session runs in a process of its
//! own (this program with the host's address, see `main`), which opens the
//! video window: the list stays responsive, and a session that fails cannot
//! take the list with it. The list hears back from the session through its
//! exit code and its output, and gives it a pairing code through its input:
//! the session keeps its connection open meanwhile, so the host shows its
//! code on its own screen until pairing is done.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::theme::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use periscope_core::hosts::{self, Entry, RecentHosts, Seen, Status};
use periscope_core::identity::Fingerprint;
use periscope_core::local_session::{self, LocalSession};
use periscope_core::permissions::{self as host_permissions, Missing, Permissions};
use periscope_core::service::{self as service_status, Status as ServiceStatus};
use periscope_core::trust::TrustStore;

use crate::discover::{self, Change};
use crate::service::{self, Outcome};
use crate::update::{self, State as UpdateState};

/// Sends the pair dialog's code; false while the code is not six digits.
type Submit = dyn Fn(&mut Window, &mut App) -> bool;

/// The exit code of a session whose pairing the user cancelled.
pub const CANCELLED: i32 = 3;

/// The line a session prints when the host asks for a pairing code. The
/// list then writes the code, or closes the session's input to cancel.
pub const ASK_CODE: &str = "Pairing code, please";

/// The line a session prints once it is through the handshake.
pub const CONNECTED: &str = "Connected to ";

/// The start of the line a session prints every second with its frame
/// rate, bitrate and round trip, for its host's card.
pub const STATS: &str = "Stats: ";

/// The dark theme: GitHub Dark, the same colours as grit's.
const THEMES: &str = include_str!("../resources/themes.json");
const DARK_THEME: &str = "GitHub Dark";

/// Makes GitHub Dark the dark theme.
fn load_dark_theme(cx: &mut App) {
    // The file ships inside periscope; a test checks that it parses.
    let _ = ThemeRegistry::global_mut(cx).load_themes_from_str(THEMES);
    if let Some(dark) = ThemeRegistry::global(cx).themes().get(DARK_THEME).cloned() {
        Theme::global_mut(cx).dark_theme = dark;
    }
}

actions!(periscope, [Quit]);

/// The app menu, with Quit on Command+Q. Without it, Command+Q does
/// nothing on a Mac. Windows has no app menu; closing the window quits.
/// The window handles Quit: see [`HostsWindow::quit`].
fn add_menu(cx: &mut App) {
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    }
    cx.set_menus([Menu {
        name: "Periscope".into(),
        items: vec![MenuItem::action("Quit Periscope", Quit)],
        disabled: false,
    }]);
}

/// Opens the window and runs until it closes.
pub fn run(dir: PathBuf, name: String, fingerprint: String) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            load_dark_theme(cx);
            add_menu(cx);
            let bounds = Bounds::centered(None, size(px(1000.), px(720.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(420.), px(360.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Periscope".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| HostsWindow::new(dir, name, fingerprint, window, cx))
            })
            .expect("could not open the periscope window");
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}

/// Light or dark. System follows the computer's setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    /// What `theme.txt` in the data folder says; System if it says nothing
    /// that makes sense.
    fn parse(text: &str) -> Self {
        match text.trim() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The one the header's button changes to.
    fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    fn mode(self, window: &Window) -> ThemeMode {
        match self {
            Self::Light => ThemeMode::Light,
            Self::Dark => ThemeMode::Dark,
            Self::System => match window.appearance() {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
                _ => ThemeMode::Light,
            },
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::System => IconName::SunMoon,
            Self::Light => IconName::Sun,
            Self::Dark => IconName::Moon,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::System => "Theme: as the system",
            Self::Light => "Theme: light",
            Self::Dark => "Theme: dark",
        }
    }
}

/// A host to connect to: its name for the list and the session's title,
/// its address, and for a paired host its fingerprint, so the session
/// refuses another computer that answers at that address.
#[derive(Clone)]
struct Target {
    name: String,
    addr: String,
    fingerprint: Option<Fingerprint>,
}

/// A session this window started, by host name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Session {
    Connecting,
    Connected,
}

/// What a session's process says.
enum News {
    /// The host wants a pairing code, which goes to `input`.
    NeedsCode {
        target: Target,
        /// The host had paired with this viewer and has forgotten it.
        forgotten: bool,
        input: ChildStdin,
    },
    Connected(String),
    /// The session's frame rate, bitrate and round trip, every second.
    Stats {
        name: String,
        text: String,
    },
    Ended {
        target: Target,
        code: Option<i32>,
        /// The last line of its errors.
        message: String,
    },
}

/// How long the list waits for this computer's service host to show up on
/// the network before it says the service is not running.
const SERVICE_WAIT: Duration = Duration::from_secs(10);

/// What the list knows about the host service on this computer (macOS).
struct HostService {
    /// Whether the list offers it: on macOS, with the host next to the app.
    offered: bool,
    /// What its launchd file says: `None` until read, then `Some(None)`
    /// when it is not installed.
    agent: Option<Option<service::Agent>>,
    /// An action under way, for the footer.
    busy: Option<&'static str>,
    /// When the list began to wait for the service's host to show up.
    since: Instant,
    _task: Option<Task<()>>,
    _timer: Option<Task<()>>,
}

/// What a button asks of the host service.
#[derive(Clone, Copy)]
enum ServiceAction {
    Install,
    Reinstall,
    Remove,
    Restart,
}

struct HostsWindow {
    dir: PathBuf,
    /// This machine's name, which the list leaves out.
    name: String,
    /// This machine's name and fingerprint, for the footer.
    me: SharedString,
    search: Entity<InputState>,
    query: String,
    seen: Vec<Seen>,
    trusted: TrustStore,
    recent: RecentHosts,
    sessions: HashMap<String, Session>,
    /// What each connected session last said of its frame rate, bitrate
    /// and round trip, by host name.
    stats: HashMap<String, SharedString>,
    /// The hosts whose pairing code a dialog asks for, the newest dialog
    /// last.
    pairing: Vec<String>,
    theme: ThemeChoice,
    error: Option<SharedString>,
    news: UnboundedSender<News>,
    /// A viewer connected to this computer's host.
    /// With the folder its file is in, where Disconnect writes.
    local: Option<(PathBuf, LocalSession)>,
    /// What this computer's host may do, while it runs.
    permissions: Option<Permissions>,
    /// The session Disconnect was clicked for, until the host ends it.
    ending: Option<u64>,
    /// What the footer says about updates.
    update: UpdateState,
    /// A check or download. Dropping it stops listening for the answer.
    _update_task: Option<Task<()>>,
    host_service: HostService,
    /// The mDNS search. Dropping it stops it.
    mdns: Option<discover::Watch>,
    _browse: Option<Task<()>>,
    _local_watch: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl HostsWindow {
    fn new(
        dir: PathBuf,
        name: String,
        fingerprint: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let me = format!("This viewer: {name}  ·  fingerprint {fingerprint}");
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Find a host, or type its address (192.168.1.20)")
        });
        let mut subscriptions = vec![cx.subscribe_in(
            &search,
            window,
            |this: &mut Self, search, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.query = search.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.connect_to_typed(window, cx),
                _ => {}
            },
        )];
        // A damaged list of paired hosts is shown, not fixed: the window
        // goes on with an empty one that is never saved over it.
        let mut error = None;
        let demo_hosts = if crate::demo::active() {
            crate::demo::prepare(&dir)
                .map_err(|err| error = Some(format!("{err:#}").into()))
                .ok()
        } else {
            None
        };
        let trusted = TrustStore::load(&dir.join("trusted-hosts.txt")).unwrap_or_else(|err| {
            error = Some(format!("{err:#}").into());
            TrustStore::load(&dir.join("trusted-hosts.unread.txt")).expect("an empty list")
        });
        let recent = RecentHosts::load(&dir.join("recent-hosts.txt")).unwrap_or_else(|err| {
            error = Some(format!("{err:#}").into());
            RecentHosts::load(&dir.join("recent-hosts.unread.txt")).expect("an empty list")
        });

        let (news, mut news_rx) = unbounded::<News>();
        let tasks = vec![cx.spawn_in(window, async move |this, cx| {
            while let Some(news) = news_rx.next().await {
                if this
                    .update_in(cx, |this, window, cx| this.on_news(news, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })];

        let theme =
            ThemeChoice::parse(&std::fs::read_to_string(dir.join("theme.txt")).unwrap_or_default());
        let mut this = Self {
            dir,
            name,
            me: me.into(),
            search,
            query: String::new(),
            seen: Vec::new(),
            trusted,
            recent,
            sessions: HashMap::new(),
            stats: HashMap::new(),
            pairing: Vec::new(),
            theme,
            error,
            news,
            local: None,
            permissions: None,
            ending: None,
            update: UpdateState::Idle,
            _update_task: None,
            host_service: HostService {
                offered: demo_hosts.is_none() && service::offered(),
                agent: None,
                busy: None,
                since: Instant::now(),
                _task: None,
                _timer: None,
            },
            mdns: None,
            _browse: None,
            _local_watch: None,
            _tasks: tasks,
            _subscriptions: Vec::new(),
        };
        // Follows the system between light and dark while it is the choice.
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme == ThemeChoice::System {
                this.apply_theme(window, cx);
            }
        }));
        this._subscriptions = subscriptions;
        this.apply_theme(window, cx);
        if crate::update::SPEC.checks_enabled() {
            this.check_for_updates(false, cx);
        }
        match demo_hosts {
            Some(hosts) => {
                this.seen = hosts;
                this.local = Some((this.dir.clone(), crate::demo::local_session()));
            }
            None => {
                this.browse(cx);
                this.watch_local(cx);
            }
        }
        this.read_service(cx);
        this.ask_before_quitting(window, cx);
        this
    }

    /// Quitting the app does not end a session into this computer: the
    /// host service serves it. So Quit, and closing the window, which
    /// quits, ask first while someone is connected.
    fn ask_before_quitting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let handle = window.window_handle();
        (**cx).on_action(move |_: &Quit, cx: &mut App| {
            let this = this.clone();
            // Command+Q arrives while the window is being updated, when it
            // cannot be updated again, so this waits for that to finish.
            cx.defer(move |cx| {
                let asked = handle.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.quit(window, cx))
                });
                if !matches!(asked, Ok(Ok(()))) {
                    cx.quit();
                }
            });
        });
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| !this.ask_to_end_session(window, cx))
                .unwrap_or(true)
        });
    }

    /// Quits, or asks first if someone is connected to this computer.
    fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ask_to_end_session(window, cx) {
            cx.quit();
        }
    }

    /// If someone is connected to this computer, asks whether to end their
    /// session before quitting, and returns true. Then quitting is up to
    /// the dialog.
    fn ask_to_end_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((_, session)) = self.local.clone() else {
            return false;
        };
        let this = cx.entity().downgrade();
        let viewer: SharedString = session.viewer.clone().into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (end, keep) = (this.clone(), this.clone());
            alert
                .title(format!("{viewer} is connected to this computer"))
                .description(format!(
                    "Quitting Periscope does not end {viewer}'s session: the host service keeps serving it. End it too?"
                ))
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("quit-cancel")
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("quit-keep")
                                .label("Quit and keep it")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = keep.update(cx, |_, cx| cx.quit());
                                }),
                        )
                        .child(
                            Button::new("quit-end")
                                .label("End session and quit")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = end.update(cx, |this, cx| this.end_session_and_quit(cx));
                                }),
                        ),
                )
        });
        true
    }

    /// Asks the host to end the session, then quits. The host checks for the
    /// request every second, so it need not wait.
    fn end_session_and_quit(&mut self, cx: &mut Context<Self>) {
        let Some((dir, session)) = self.local.clone() else {
            cx.quit();
            return;
        };
        if crate::demo::active() {
            cx.quit();
            return;
        }
        match local_session::request_end(&dir, session.since) {
            Ok(()) => cx.quit(),
            Err(err) => {
                self.error =
                    Some(format!("Could not disconnect {}: {err:#}", session.viewer).into());
                cx.notify();
            }
        }
    }

    /// Asks this computer's host to end the session the banner shows.
    fn disconnect_local(&mut self, cx: &mut Context<Self>) {
        let Some((dir, session)) = self.local.clone() else {
            return;
        };
        if crate::demo::active() {
            self.local = None;
            cx.notify();
            return;
        }
        self.ending = Some(session.since);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let since = session.since;
            let asked = cx
                .background_spawn(async move { local_session::request_end(&dir, since) })
                .await;
            // The banner goes when the host has ended the session. If it is
            // still there after a while, say so and let the button be used
            // again.
            let result = match asked {
                Err(err) => Err(format!("Could not disconnect {}: {err:#}", session.viewer)),
                Ok(()) => {
                    cx.background_executor().timer(Duration::from_secs(8)).await;
                    let still = this
                        .read_with(cx, |this, _| {
                            this.local.as_ref().is_some_and(|(_, s)| s.since == since)
                        })
                        .unwrap_or(false);
                    if still {
                        Err(format!(
                            "{} is still connected. Try again, or stop the host.",
                            session.viewer
                        ))
                    } else {
                        Ok(())
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                if let Err(message) = result {
                    this.error = Some(message.into());
                    this.ending = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads, every two seconds, who is connected to this computer's host.
    fn watch_local(&mut self, cx: &mut Context<Self>) {
        let folders = local_session::folders();
        self._local_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let read = folders.clone();
                let (session, permissions) = cx
                    .background_spawn(async move {
                        let now = now();
                        (
                            local_session::read(&read, now),
                            host_permissions::read(&read, now),
                        )
                    })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    if permissions != this.permissions {
                        this.permissions = permissions;
                        cx.notify();
                    }
                    // Notified while connected too, so "For 12 min" keeps up.
                    if session.is_some() || this.local.is_some() {
                        let still_ending = session
                            .as_ref()
                            .is_some_and(|(_, s)| Some(s.since) == this.ending);
                        if !still_ending {
                            this.ending = None;
                        }
                        this.local = session;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        }));
    }

    /// Starts looking for hosts afresh, after stopping the old search.
    fn browse(&mut self, cx: &mut Context<Self>) {
        self.mdns = None;
        self.seen.clear();
        self.wait_for_service(cx);
        let (tx, mut rx) = unbounded::<Change>();
        match discover::watch(move |change| tx.unbounded_send(change).is_ok()) {
            Ok(watch) => self.mdns = Some(watch),
            Err(err) => self.error = Some(format!("Could not look for hosts: {err:#}").into()),
        }
        self._browse = Some(cx.spawn(async move |this, cx| {
            while let Some(change) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    match change {
                        Change::Found(host) => {
                            this.seen.retain(|s| s.name != host.name);
                            this.seen.push(host);
                        }
                        Change::Gone(name) => this.seen.retain(|s| s.name != name),
                        // A terminal or another window may have paired
                        // or connected meanwhile: the files are small.
                        Change::Asked => this.reload(),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn apply_theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        Theme::change(self.theme.mode(window), Some(window), cx);
        cx.notify();
    }

    /// Changes to the next theme and remembers it.
    fn next_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme = self.theme.next();
        // Losing it only means the next start uses the system's.
        let _ = std::fs::write(self.dir.join("theme.txt"), self.theme.as_str());
        self.apply_theme(window, cx);
    }

    /// Reads the paired and recent hosts again, after a session may have
    /// changed them.
    fn reload(&mut self) {
        if let Ok(trusted) = TrustStore::load(&self.dir.join("trusted-hosts.txt")) {
            self.trusted = trusted;
        }
        if let Ok(recent) = RecentHosts::load(&self.dir.join("recent-hosts.txt")) {
            self.recent = recent;
        }
    }

    fn connect_to_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.query.trim().to_string();
        if hosts::looks_like_address(&text) {
            self.connect(
                Target {
                    name: text.clone(),
                    addr: text,
                    fingerprint: None,
                },
                window,
                cx,
            );
        }
    }

    /// Starts a session with `target` in a process of its own.
    fn connect(&mut self, target: Target, _window: &mut Window, cx: &mut Context<Self>) {
        if self.sessions.contains_key(&target.name) {
            return;
        }
        self.error = None;
        match start_session(&target, self.news.clone()) {
            Ok(()) => {
                self.sessions.insert(target.name, Session::Connecting);
            }
            Err(err) => {
                self.error = Some(format!("Could not start the session: {err:#}").into());
            }
        }
        cx.notify();
    }

    fn on_news(&mut self, news: News, window: &mut Window, cx: &mut Context<Self>) {
        match news {
            News::NeedsCode {
                target,
                forgotten,
                input,
            } => {
                let note = forgotten.then(|| {
                    format!(
                        "{} has forgotten this viewer, so the two must pair again.",
                        target.name
                    )
                });
                self.ask_code(target, note, input, window, cx);
            }
            News::Connected(name) => {
                self.sessions.insert(name, Session::Connected);
                // It may have just paired: move it to the paired list.
                self.reload();
            }
            News::Stats { name, text } => {
                self.stats.insert(name, text.into());
            }
            News::Ended {
                target,
                code,
                message,
            } => {
                self.sessions.remove(&target.name);
                self.stats.remove(&target.name);
                self.reload();
                // The host gave up waiting for the code, or the session
                // failed: its dialog is no use any more. Only the newest
                // dialog can be closed; an older one stays, and does no
                // harm.
                if self.pairing.last() == Some(&target.name) {
                    window.close_dialog(cx);
                }
                self.pairing_closed(&target.name);
                match code {
                    Some(0) | Some(CANCELLED) => {}
                    _ => {
                        self.error = Some(failure(&target.name, &message).into());
                    }
                }
            }
        }
        cx.notify();
    }

    /// The pairing dialog for `name` is gone.
    fn pairing_closed(&mut self, name: &str) {
        self.pairing.retain(|n| n != name);
    }

    /// Asks for the code `target` shows on its screen, and gives it to the
    /// session waiting on `session`. Closing the dialog any other way
    /// closes the session's input, which cancels the pairing.
    fn ask_code(
        &mut self,
        target: Target,
        note: Option<String>,
        session: ChildStdin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pairing_closed(&target.name);
        self.pairing.push(target.name.clone());
        let name: SharedString = target.name.clone().into();
        let closed = {
            let (this, name) = (cx.entity().downgrade(), name.clone());
            Rc::new(move |cx: &mut App| {
                let _ = this.update(cx, |this, _| this.pairing_closed(&name));
            })
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Six-digit code"));
        let session = Rc::new(RefCell::new(Some(session)));
        let submit: Rc<Submit> = {
            let (input, session, closed) = (input.clone(), session.clone(), closed.clone());
            Rc::new(move |_window, cx| {
                let code: String = input
                    .read(cx)
                    .value()
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect();
                if code.len() != 6 {
                    return false;
                }
                if let Some(mut stdin) = session.borrow_mut().take() {
                    // A session that is gone reports its own error.
                    let _ = writeln!(stdin, "{code}");
                }
                closed(cx);
                true
            })
        };
        let first = Cell::new(true);
        let title: SharedString = format!("Pair with {}", target.name).into();
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            let muted = cx.theme().muted_foreground;
            let (on_ok, on_click) = (submit.clone(), submit.clone());
            let on_close = closed.clone();
            dialog
                .title(title.clone())
                .w(px(440.))
                // Escape or a click beside the dialog.
                .on_close(move |_, _, cx| on_close(cx))
                .child(
                    v_flex()
                        .gap_3()
                        .when_some(note.clone(), |el, note| {
                            el.child(div().text_sm().child(note))
                        })
                        .child(div().text_sm().child(
                            "The host shows a six-digit code on its screen now. Type it here, or ask the person at that computer to read it out.",
                        ))
                        .child(Input::new(&input).large())
                        .child(div().text_xs().text_color(muted).child(
                            "After this the two remember each other. A paired host that asks for a code again is a warning sign.",
                        )),
                )
                .on_ok(move |_, window, cx| on_ok(window, cx))
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child({
                            let (session, closed) = (session.clone(), closed.clone());
                            Button::new("pair-cancel")
                                .label("Cancel")
                                .on_click(move |_, window, cx| {
                                    session.borrow_mut().take();
                                    closed(cx);
                                    window.close_dialog(cx);
                                })
                        })
                        .child(
                            Button::new("pair-ok")
                                .label("Pair and connect")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    if on_click(window, cx) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
    }

    /// Asks GitHub for a newer release. `asked`: the user clicked Check for
    /// updates, so the footer says what it found even if there is nothing.
    fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        if asked {
            self.update = UpdateState::Checking;
        }
        let task = cx.background_spawn(async move { update::check(asked) });
        self._update_task = Some(cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                this.update = found;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Downloads the offered release on a thread of its own, showing how far
    /// it got.
    fn download_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Available(release) = &self.update else {
            return;
        };
        let release = release.clone();
        let version = release.version.to_string();
        self.update = UpdateState::Downloading {
            version: version.clone(),
            done: 0,
            total: release.asset.size,
        };
        let (tx, mut rx) = unbounded::<Result<(u64, u64), Option<String>>>();
        std::thread::spawn(move || {
            let progress = tx.clone();
            let result = update::download(&release, |done, total| {
                let _ = progress.unbounded_send(Ok((done, total)));
            });
            let _ = tx.unbounded_send(Err(result.err().map(|err| format!("{err:#}"))));
        });
        self._update_task = Some(cx.spawn(async move |this, cx| {
            while let Some(message) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    this.update = match message {
                        Ok((done, total)) => UpdateState::Downloading {
                            version: version.clone(),
                            done,
                            total,
                        },
                        Err(None) => UpdateState::Ready(version.clone()),
                        Err(Some(err)) => UpdateState::Failed {
                            text: format!("Could not update to Periscope {version}: {err}"),
                            page: Some(format!(
                                "https://github.com/{}/releases/latest",
                                crate::update::SPEC.repo
                            )),
                        },
                    };
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    /// Installs the downloaded release and starts it, after asking when
    /// that would end sessions: the setup closes them.
    fn restart_to_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.sessions.len();
        if open == 0 {
            self.restart_now(cx);
            return;
        }
        let this = cx.entity().downgrade();
        let body: SharedString = if open == 1 {
            "Updating closes the session that is open.".into()
        } else {
            format!("Updating closes the {open} sessions that are open.").into()
        };
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Restart to update?")
                .description(body.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("update-cancel")
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("update-ok")
                                .label("Restart to update")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = this.update(cx, |this, cx| this.restart_now(cx));
                                }),
                        ),
                )
        });
    }

    fn restart_now(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Ready(version) = &self.update else {
            return;
        };
        match update::restart(version) {
            Ok(()) => cx.quit(),
            Err(err) => {
                self.update = UpdateState::Failed {
                    text: format!("Could not install Periscope {version}: {err:#}"),
                    page: None,
                };
                cx.notify();
            }
        }
    }

    /// The footer's right side: what it says about updates, and its buttons.
    fn update_footer(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let text = |text: String| div().min_w_0().truncate().child(text).into_any_element();
        let check = |label: &'static str, cx: &mut Context<Self>| {
            Button::new("check-updates")
                .label(label)
                .ghost()
                .xsmall()
                .flex_none()
                .loading(matches!(self.update, UpdateState::Checking))
                .disabled(matches!(self.update, UpdateState::Checking))
                .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(true, cx)))
                .into_any_element()
        };
        let page = |url: String| {
            Button::new("release-page")
                .label("Release page")
                .ghost()
                .xsmall()
                .flex_none()
                .on_click(move |_, _, cx| cx.open_url(&url))
                .into_any_element()
        };
        let version = env!("CARGO_PKG_VERSION");
        match &self.update {
            UpdateState::Idle => vec![
                text(format!("Periscope {version}")),
                check("Check for updates", cx),
            ],
            UpdateState::Checking => vec![
                text("Checking for updates…".into()),
                check("Check for updates", cx),
            ],
            UpdateState::Latest => vec![
                text(format!("Periscope {version} is the latest version.")),
                check("Check for updates", cx),
            ],
            UpdateState::Available(release) => vec![
                text(format!("Periscope {} is available", release.version)),
                Button::new("update")
                    .label("Update")
                    .primary()
                    .xsmall()
                    .flex_none()
                    .on_click(cx.listener(|this, _, _, cx| this.download_update(cx)))
                    .into_any_element(),
            ],
            UpdateState::Elsewhere(release) => vec![
                text(format!("Periscope {} is out", release.version)),
                page(release.page_url.clone()),
            ],
            UpdateState::Downloading {
                version,
                done,
                total,
            } => {
                let percent = (done * 100).checked_div(*total).unwrap_or(0).min(100);
                vec![text(format!("Downloading Periscope {version}… {percent}%"))]
            }
            UpdateState::Ready(version) => vec![
                text(format!("Periscope {version} is ready")),
                Button::new("restart-to-update")
                    .label("Restart to update")
                    .primary()
                    .xsmall()
                    .flex_none()
                    .on_click(cx.listener(|this, _, window, cx| this.restart_to_update(window, cx)))
                    .into_any_element(),
            ],
            UpdateState::Failed {
                text: failed,
                page: url,
            } => {
                let mut row = vec![
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().danger)
                        .child(failed.clone())
                        .into_any_element(),
                ];
                if let Some(url) = url {
                    row.push(page(url.clone()));
                }
                row.push(check("Check again", cx));
                row
            }
        }
    }

    /// Reads what the host service's launchd file says, on a thread of its
    /// own: it runs the service's program to ask its version.
    fn read_service(&mut self, cx: &mut Context<Self>) {
        if !self.host_service.offered {
            return;
        }
        let task = cx.background_spawn(async move { service::read() });
        self.host_service._task = Some(cx.spawn(async move |this, cx| {
            let agent = task.await;
            let _ = this.update(cx, |this, cx| {
                this.host_service.agent = Some(agent);
                cx.notify();
            });
        }));
    }

    /// Starts waiting for the service's host to show up on the network, and
    /// looks again once the wait is over.
    fn wait_for_service(&mut self, cx: &mut Context<Self>) {
        self.host_service.since = Instant::now();
        self.host_service._timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SERVICE_WAIT + Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// The host service's state, or `None` when the list does not offer it
    /// or has not read it yet.
    fn service_status(&self) -> Option<ServiceStatus> {
        if let Some(status) = crate::demo::service_status() {
            return Some(status);
        }
        let service = &self.host_service;
        let agent = service.agent.as_ref().filter(|_| service.offered)?;
        let running = self
            .seen
            .iter()
            .find(|seen| seen.name == self.name && seen.service)
            .and_then(|seen| seen.app_version.as_deref());
        Some(service_status::status(
            agent.as_ref().map(|agent| &agent.installed),
            env!("CARGO_PKG_VERSION"),
            running,
            service.since.elapsed() >= SERVICE_WAIT,
        ))
    }

    /// Asks before installing or removing the service, then does it.
    fn confirm_service(
        &mut self,
        action: ServiceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, body, label): (SharedString, SharedString, &'static str) = match action {
            ServiceAction::Install => (
                "Install the host service?".into(),
                "Paired viewers can then see and control this Mac, also at the login window. It starts by itself, in the sessions of administrators. macOS asks for an administrator's password, then for Screen Recording permission.".into(),
                "Install",
            ),
            ServiceAction::Remove => (
                "Remove the host service?".into(),
                "Viewers can then reach this Mac only while someone runs the host by hand. Its paired viewers are kept.".into(),
                "Remove",
            ),
            ServiceAction::Reinstall | ServiceAction::Restart => {
                self.run_service(action, cx);
                return;
            }
        };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert.title(title.clone()).description(body.clone()).footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("service-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("service-ok")
                            .label(label)
                            .when(matches!(action, ServiceAction::Remove), |b| {
                                b.with_variant(ButtonVariant::Danger)
                            })
                            .when(matches!(action, ServiceAction::Install), |b| b.primary())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = this.update(cx, |this, cx| this.run_service(action, cx));
                            }),
                    ),
            )
        });
    }

    /// Does `action` on a thread of its own; macOS may ask for a password
    /// meanwhile. Then reads the service again.
    fn run_service(&mut self, action: ServiceAction, cx: &mut Context<Self>) {
        if self.host_service.busy.is_some() {
            return;
        }
        let host_args = self
            .host_service
            .agent
            .clone()
            .flatten()
            .map(|agent| agent.host_args)
            .unwrap_or_default();
        self.host_service.busy = Some(match action {
            ServiceAction::Install => "Installing the host service…",
            ServiceAction::Reinstall => "Reinstalling the host service…",
            ServiceAction::Remove => "Removing the host service…",
            ServiceAction::Restart => "Restarting the host service…",
        });
        let task = cx.background_spawn(async move {
            match action {
                ServiceAction::Install => service::install(&host_args),
                ServiceAction::Reinstall => service::reinstall(&host_args),
                ServiceAction::Remove => service::uninstall(),
                ServiceAction::Restart => service::restart().map(|()| Outcome::Done),
            }
        });
        self.host_service._task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.host_service.busy = None;
                match result {
                    Ok(Outcome::Done) => this.wait_for_service(cx),
                    Ok(Outcome::Cancelled) => {}
                    Err(err) => {
                        this.error =
                            Some(format!("Could not change the host service: {err:#}").into());
                    }
                }
                this.read_service(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// A warning about the host service, with what can fix it.
    fn service_banner(&self, status: &ServiceStatus, cx: &mut Context<Self>) -> Option<AnyElement> {
        let warning = status.warning(env!("CARGO_PKG_VERSION"))?;
        let theme = cx.theme().clone();
        let busy = self.host_service.busy.is_some();
        let button =
            |id: &'static str,
             label: &'static str,
             action: ServiceAction,
             cx: &mut Context<Self>| {
                Button::new(id)
                    .label(label)
                    .small()
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.confirm_service(action, window, cx)
                    }))
                    .into_any_element()
            };
        let mut buttons = Vec::new();
        match status {
            ServiceStatus::ProgramMissing { .. } | ServiceStatus::OtherVersion { .. } => {
                buttons.push(button(
                    "service-reinstall",
                    "Reinstall",
                    ServiceAction::Reinstall,
                    cx,
                ));
            }
            ServiceStatus::NotRestarted { .. } => {
                buttons.push(button(
                    "service-restart",
                    "Restart now",
                    ServiceAction::Restart,
                    cx,
                ));
            }
            ServiceStatus::NotRunning => {
                buttons.push(
                    Button::new("service-privacy")
                        .label("Open Privacy settings")
                        .small()
                        .on_click(|_, _, cx| cx.open_url(service::PRIVACY_SETTINGS))
                        .into_any_element(),
                );
                buttons.push(button(
                    "service-restart",
                    "Restart",
                    ServiceAction::Restart,
                    cx,
                ));
            }
            _ => {}
        }
        Some(
            h_flex()
                .items_start()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_lg()
                .bg(theme.warning.opacity(0.1))
                .border_1()
                .border_color(theme.warning.opacity(0.4))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .flex_none()
                        .text_color(theme.warning),
                )
                // `min_w_0` lets a long warning wrap instead of pushing the
                // buttons out of the window; the buttons go under it, so a
                // narrow window still has room for both.
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(div().text_sm().child(warning))
                        .when(!buttons.is_empty(), |el| {
                            el.child(h_flex().flex_wrap().gap_2().children(buttons))
                        }),
                )
                .into_any_element(),
        )
    }

    /// A warning when this computer's host lacks a permission, with a
    /// button to each setting, and Restart for the service: macOS may tell
    /// a running host about a new permission only when it starts again.
    fn permissions_banner(
        &self,
        service: Option<&ServiceStatus>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let permissions = crate::demo::permissions().or(self.permissions)?;
        let app = service::app_path().unwrap_or_else(|| "Periscope.app".into());
        let warning = permissions.warning(&app)?;
        let theme = cx.theme().clone();
        let busy = self.host_service.busy.is_some();
        let mut buttons: Vec<AnyElement> = permissions
            .missing()
            .into_iter()
            .map(|missing| {
                let (id, url) = match missing {
                    Missing::Screen => ("open-screen-recording", service::PRIVACY_SETTINGS),
                    Missing::Input => ("open-accessibility", service::ACCESSIBILITY_SETTINGS),
                };
                Button::new(id)
                    .label(format!("Open {} settings", missing.setting()))
                    .small()
                    .on_click(move |_, _, cx| cx.open_url(url))
                    .into_any_element()
            })
            .collect();
        let installed =
            service.is_some_and(|status| !matches!(status, ServiceStatus::NotInstalled));
        if installed {
            buttons.push(
                Button::new("permissions-restart")
                    .label("Restart the host")
                    .small()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.confirm_service(ServiceAction::Restart, window, cx)
                    }))
                    .into_any_element(),
            );
        }
        Some(
            h_flex()
                .items_start()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_lg()
                .bg(theme.warning.opacity(0.1))
                .border_1()
                .border_color(theme.warning.opacity(0.4))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .flex_none()
                        .text_color(theme.warning),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(div().text_sm().child(warning))
                        .child(h_flex().flex_wrap().gap_2().children(buttons)),
                )
                .into_any_element(),
        )
    }

    /// The footer's button to install or remove the host service.
    fn service_footer(
        &self,
        status: Option<&ServiceStatus>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let status = status?;
        if let Some(busy) = self.host_service.busy {
            return Some(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(Spinner::new().xsmall())
                    .child(busy)
                    .into_any_element(),
            );
        }
        let (label, action) = match status {
            ServiceStatus::NotInstalled => ("Install host service", ServiceAction::Install),
            _ => ("Remove host service", ServiceAction::Remove),
        };
        Some(
            Button::new("service")
                .label(label)
                .ghost()
                .xsmall()
                .flex_none()
                .on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.confirm_service(action, window, cx)
                    }),
                )
                .into_any_element(),
        )
    }

    /// Asks before forgetting a paired host, then forgets it.
    fn forget(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fingerprint) = entry.fingerprint else {
            return;
        };
        let this = cx.entity().downgrade();
        let name = entry.name.clone();
        let body: SharedString =
            format!("Connecting to {name} again will need the code it shows.").into();
        let title: SharedString = format!("Forget {name}?").into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert.title(title.clone()).description(body.clone()).footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("forget-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("forget-ok")
                            .label("Forget")
                            .with_variant(ButtonVariant::Danger)
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ =
                                    this.update(cx, |this, cx| this.forget_now(fingerprint, cx));
                            }),
                    ),
            )
        });
    }

    fn forget_now(&mut self, fingerprint: Fingerprint, cx: &mut Context<Self>) {
        let result = self
            .trusted
            .remove(fingerprint)
            .and_then(|_| self.recent.forget(fingerprint));
        if let Err(err) = result {
            self.error = Some(format!("Could not forget the host: {err:#}").into());
        }
        cx.notify();
    }
}

/// Starts this program as a session with `target`, and a thread that
/// reports what it says on `news`.
fn start_session(target: &Target, news: UnboundedSender<News>) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    command
        .arg(&target.addr)
        .args(["--from-list", "--name", &target.name]);
    if let Some(fingerprint) = target.fingerprint {
        command.args(["--fingerprint", &fingerprint.to_hex()]);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A development build is a console program: no console window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let target = target.clone();
    std::thread::Builder::new()
        .name("session".into())
        .spawn(move || {
            let errors = std::thread::spawn(move || {
                stderr
                    .map(|stderr| last_line(BufReader::new(stderr)))
                    .unwrap_or_default()
            });
            let mut forgotten = false;
            if let Some(stdout) = stdout {
                each_line(BufReader::new(stdout), |line| {
                    if line.starts_with(CONNECTED) {
                        let _ = news.unbounded_send(News::Connected(target.name.clone()));
                    }
                    if let Some(text) = line.strip_prefix(STATS) {
                        let _ = news.unbounded_send(News::Stats {
                            name: target.name.clone(),
                            text: text.to_string(),
                        });
                        return;
                    }
                    forgotten |= line.contains("has forgotten this viewer");
                    if line.starts_with(ASK_CODE)
                        && let Some(input) = stdin.take()
                    {
                        let _ = news.unbounded_send(News::NeedsCode {
                            target: target.clone(),
                            forgotten,
                            input,
                        });
                    }
                });
            }
            let code = child.wait().ok().and_then(|status| status.code());
            let message = errors
                .join()
                .unwrap_or_default()
                .trim_start_matches("periscope: ")
                .to_string();
            let _ = news.unbounded_send(News::Ended {
                target,
                code,
                message,
            });
        })?;
    Ok(())
}

/// Calls `line` with each line `reader` gives, without its line break,
/// until the end. Text that is not UTF-8 is read as well as it can be,
/// rather than ending the reading and leaving the writer stuck on a full
/// pipe.
fn each_line(mut reader: impl BufRead, mut line: impl FnMut(&str)) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf);
                line(text.trim_end_matches(['\n', '\r']));
            }
        }
    }
}

/// The last line of `reader` that is not blank, trimmed. Only the list's
/// error shows a session's errors, so only that line is kept.
fn last_line(reader: impl BufRead) -> String {
    let mut last = String::new();
    each_line(reader, |line| {
        let line = line.trim();
        if !line.is_empty() {
            last = line.to_string();
        }
    });
    last
}

impl HostsWindow {
    /// Says that a viewer is connected to this computer, and who, with a
    /// button to end the session.
    fn local_banner(
        &self,
        local: &LocalSession,
        now: u64,
        theme: &gpui_kit::component::theme::Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let ending = self.ending == Some(local.since);
        h_flex()
            .gap_3()
            .px_4()
            .py_3()
            .rounded_lg()
            .bg(theme.info.opacity(0.08))
            .border_1()
            .border_color(theme.info.opacity(0.4))
            .child(
                Icon::new(IconName::ScreenShare)
                    .flex_none()
                    .text_color(theme.info)
                    .large(),
            )
            .child(
                // `min_w_0` lets long text wrap rather than push Disconnect
                // out of a narrow window.
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} is connected to this computer", local.viewer)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(local.details(now)),
                    )
                    .when_some(local.stats.as_ref(), |el, stats| {
                        el.child(div().text_sm().text_color(theme.info).child(stats.line()))
                    }),
            )
            .child(
                Button::new("disconnect-local")
                    .label(if ending {
                        "Disconnecting…"
                    } else {
                        "Disconnect"
                    })
                    .when(ending, |button| button.loading(true))
                    .flex_none()
                    .disabled(ending)
                    .tooltip(format!("End {}'s session on this computer", local.viewer))
                    .on_click(cx.listener(|this, _, _, cx| this.disconnect_local(cx))),
            )
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Render for HostsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = hosts::host_list(
            &self.seen,
            self.trusted.peers(),
            self.recent.hosts(),
            &self.query,
            &self.name,
        );
        let theme = cx.theme().clone();
        let typed_address = hosts::looks_like_address(&self.query);
        let now = now();
        let service = self.service_status();
        let permissions_banner = self.permissions_banner(service.as_ref(), cx);
        // A host that says what it lacks says more than a guess about why
        // the service does not show up.
        let service_banner = service
            .as_ref()
            .filter(|status| {
                permissions_banner.is_none() || !matches!(status, ServiceStatus::NotRunning)
            })
            .and_then(|status| self.service_banner(status, cx));
        let service_button = self.service_footer(service.as_ref(), cx);

        let header = h_flex()
            .px_6()
            .py_3()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .flex_1()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Telescope)
                            .text_color(theme.primary)
                            .large(),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child("Periscope"),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Looking for hosts on this network"),
            )
            .child(
                Button::new("theme")
                    .icon(self.theme.icon())
                    .ghost()
                    .tooltip(self.theme.label())
                    .on_click(cx.listener(|this, _, window, cx| this.next_theme(window, cx))),
            )
            .child(
                Button::new("look-again")
                    .icon(IconName::RefreshCw)
                    .ghost()
                    .tooltip("Look again")
                    .on_click(cx.listener(|this, _, _, cx| this.browse(cx))),
            );

        let search = h_flex()
            .gap_2()
            .child(
                div().flex_1().child(
                    Input::new(&self.search)
                        .large()
                        .prefix(Icon::new(IconName::Search).text_color(theme.muted_foreground))
                        .cleanable(true),
                ),
            )
            .child(
                Button::new("connect-typed")
                    .label("Connect to address")
                    .primary()
                    .large()
                    .disabled(!typed_address)
                    .on_click(cx.listener(|this, _, window, cx| this.connect_to_typed(window, cx))),
            );

        let paired_cards: Vec<AnyElement> = list
            .paired
            .iter()
            .enumerate()
            .map(|(ix, entry)| self.paired_card(ix, entry, now, cx).into_any_element())
            .collect();
        let found_rows: Vec<AnyElement> = list
            .found
            .iter()
            .enumerate()
            .map(|(ix, entry)| self.found_card(ix, entry, cx).into_any_element())
            .collect();
        // Sessions with an address typed in have no card: say how they go.
        let listed = |name: &String| {
            list.paired
                .iter()
                .chain(&list.found)
                .any(|e| &e.name == name)
        };
        let mut others: Vec<(&String, &Session)> = self
            .sessions
            .iter()
            .filter(|(name, _)| !listed(name))
            .collect();
        others.sort_by_key(|(name, _)| name.as_str());
        let others: Vec<AnyElement> = others
            .into_iter()
            .map(|(name, session)| {
                let text = match (session, self.stats.get(name.as_str())) {
                    (Session::Connecting, _) => format!("Connecting to {name}…"),
                    (Session::Connected, Some(stats)) => format!("Connected to {name}  ·  {stats}"),
                    (Session::Connected, None) => format!("Connected to {name}"),
                };
                h_flex()
                    .gap_2()
                    .text_sm()
                    .when(*session == Session::Connecting, |el| {
                        el.child(Spinner::new().small())
                    })
                    .child(text)
                    .into_any_element()
            })
            .collect();
        let no_paired = paired_cards.is_empty();
        let no_found = found_rows.is_empty();

        let body = v_flex()
            .w_full()
            .max_w(px(1100.))
            .mx_auto()
            .px_6()
            .py_5()
            .gap_6()
            .child(search)
            .children(permissions_banner)
            .children(service_banner)
            .when_some(self.local.as_ref(), |el, (_, local)| {
                el.child(self.local_banner(local, now, &theme, cx))
            })
            .children(others)
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    h_flex()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .rounded_lg()
                        .bg(theme.danger.opacity(0.1))
                        .border_1()
                        .border_color(theme.danger.opacity(0.4))
                        .child(div().flex_1().min_w_0().text_sm().child(error))
                        .child(
                            Button::new("dismiss-error")
                                .label("Dismiss")
                                .ghost()
                                .small()
                                .flex_none()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(section(
                "Paired",
                "Connect without a code",
                if no_paired {
                    vec![empty_note(
                        if self.query.trim().is_empty() {
                            "No paired hosts yet. Pair with a host below, and it shows up here."
                        } else {
                            "No paired hosts match."
                        },
                        &theme,
                    )]
                } else {
                    paired_cards
                },
                &theme,
            ))
            .child(section(
                "Found on this network",
                "Pair once with the code the host shows",
                if no_found {
                    vec![empty_note(
                        "No other hosts found yet. Start periscope-host on the machine to control.",
                        &theme,
                    )]
                } else {
                    found_rows
                },
                &theme,
            ))
            .child(div().text_sm().text_color(theme.muted_foreground).child(
                "Not listed? The host may be on another network, or its firewall may block UDP port 47800. Type its address above.",
            ));

        let footer = h_flex()
            .px_6()
            .py_2()
            .gap_4()
            .justify_between()
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                h_flex()
                    .flex_none()
                    .gap_3()
                    .child(self.me.clone())
                    .children(service_button),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .gap_3()
                    .children(self.update_footer(cx)),
            );

        let _ = window;
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(div().id("hosts").flex_1().overflow_y_scroll().child(body))
            .child(footer)
    }
}

impl HostsWindow {
    fn paired_card(
        &self,
        ix: usize,
        entry: &Entry,
        now: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let session = self.sessions.get(&entry.name).copied();
        let status = match (session, entry.status) {
            (Some(Session::Connecting), _) => Tag::info().child("Connecting"),
            (Some(Session::Connected), _) => Tag::primary().child("Connected"),
            (None, Status::Online) => Tag::success().child("Online"),
            (None, Status::InUse) => Tag::warning().child("In use"),
            (None, Status::Offline) => Tag::secondary().child("Offline"),
        };
        let mut facts: Vec<String> = Vec::new();
        if let Some(n) = entry.screens {
            facts.push(hosts::screens_label(n));
        }
        if let Some(used) = entry.used {
            facts.push(hosts::last_used(now, used));
        }
        if entry.service {
            facts.push("Runs as a service".into());
        }
        if let Some(version) = &entry.app_version {
            facts.push(format!("Periscope {version}"));
        }
        let target = entry.addr.map(|addr| Target {
            name: entry.name.clone(),
            addr: addr.to_string(),
            fingerprint: entry.fingerprint,
        });
        let can_connect = entry.status == Status::Online
            && session.is_none()
            && target.is_some()
            && entry.mismatch.is_none();
        let why: Option<SharedString> = match (session, entry.status) {
            (Some(_), _) => None,
            (None, Status::InUse) => Some("Another viewer is connected".into()),
            (None, Status::Offline) => Some("Not on the network".into()),
            _ => entry.mismatch.clone().map(Into::into),
        };
        let forget_entry = entry.clone();
        card(&theme)
            .when(entry.status == Status::Offline, |el| el.opacity(0.75))
            .child(
                h_flex()
                    .gap_3()
                    .child(os_icon(entry.os.as_deref(), &theme))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(subtitle(entry)),
                            ),
                    )
                    .child(status.outline().small()),
            )
            .when(!facts.is_empty(), |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(facts.join("  ·  ")),
                )
            })
            .when_some(entry.mismatch.clone(), |el, mismatch| {
                el.child(div().text_sm().text_color(theme.warning).child(mismatch))
            })
            .when_some(
                session
                    .filter(|s| *s == Session::Connected)
                    .and(self.stats.get(&entry.name).cloned()),
                |el, stats| {
                    el.child(
                        div()
                            .text_sm()
                            .text_color(theme.success)
                            .truncate()
                            .child(stats),
                    )
                },
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("connect-{ix}")))
                            .label("Connect")
                            .primary()
                            .loading(session == Some(Session::Connecting))
                            .disabled(!can_connect)
                            .when_some(why, |b, why| b.tooltip(why))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(target) = target.clone() {
                                    this.connect(target, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("forget-{ix}")))
                            .label("Forget")
                            .ghost()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.forget(&forget_entry, window, cx)
                            })),
                    ),
            )
    }

    fn found_card(&self, ix: usize, entry: &Entry, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let session = self.sessions.get(&entry.name).copied();
        let target = entry.addr.map(|addr| Target {
            name: entry.name.clone(),
            addr: addr.to_string(),
            // Not paired yet: pairing checks who it is.
            fingerprint: None,
        });
        let busy = entry.status == Status::InUse;
        let why: Option<SharedString> = if busy {
            Some("Another viewer is connected".into())
        } else {
            entry.mismatch.clone().map(Into::into)
        };
        let note = match (&entry.mismatch, &entry.app_version) {
            (Some(mismatch), _) => Some((mismatch.clone(), theme.warning)),
            (None, Some(version)) => Some((format!("Periscope {version}"), theme.muted_foreground)),
            (None, None) => None,
        };
        card(&theme)
            .child(
                h_flex()
                    .gap_3()
                    .child(os_icon(entry.os.as_deref(), &theme))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(subtitle(entry)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("pair-{ix}")))
                            .label("Pair")
                            .outline()
                            .loading(session.is_some())
                            .disabled(
                                session.is_some()
                                    || busy
                                    || target.is_none()
                                    || entry.mismatch.is_some(),
                            )
                            .when_some(why, |b, why| b.tooltip(why))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(target) = target.clone() {
                                    this.connect(target, window, cx);
                                }
                            })),
                    ),
            )
            .when_some(note, |el, (note, color)| {
                el.child(div().text_sm().text_color(color).child(note))
            })
    }
}

/// What the window says when a session ends with an error.
fn failure(name: &str, message: &str) -> String {
    if message.is_empty() {
        format!("The session with {name} stopped.")
    } else if message.starts_with("could not") {
        // It already says what failed.
        let mut text = message.to_string();
        text[..1].make_ascii_uppercase();
        text
    } else {
        format!("Could not connect to {name}: {message}")
    }
}

/// "Windows  ·  192.168.1.20".
fn subtitle(entry: &Entry) -> String {
    let mut parts = Vec::new();
    if let Some(os) = &entry.os {
        parts.push(hosts::os_label(os).to_string());
    }
    if let Some(addr) = entry.addr {
        parts.push(addr.ip().to_string());
    }
    parts.join("  ·  ")
}

fn card(theme: &gpui_kit::component::Theme) -> Div {
    v_flex()
        .w(px(330.))
        .p_4()
        .gap_3()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.4))
}

fn os_icon(os: Option<&str>, theme: &gpui_kit::component::Theme) -> impl IntoElement {
    let icon = if os == Some("macos") {
        IconName::Laptop
    } else {
        IconName::Monitor
    };
    div()
        .size(px(40.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(theme.primary.opacity(0.1))
        .child(Icon::new(icon).text_color(theme.primary).large())
}

fn section(
    title: &'static str,
    note: &'static str,
    items: Vec<AnyElement>,
    theme: &gpui_kit::component::Theme,
) -> impl IntoElement {
    v_flex()
        .gap_3()
        .child(
            h_flex()
                .gap_2()
                .items_baseline()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(note),
                ),
        )
        .child(h_flex().flex_wrap().gap_3().items_start().children(items))
}

fn empty_note(text: &'static str, theme: &gpui_kit::component::Theme) -> AnyElement {
    div()
        .w_full()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_dashed()
        .border_color(theme.border)
        .text_sm()
        .text_color(theme.muted_foreground)
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob brings a `test` attribute of its own.
    use super::{DARK_THEME, THEMES, ThemeChoice, each_line, last_line};
    use gpui_kit::component::theme::{ThemeMode, ThemeSet};

    #[test]
    fn only_the_last_line_of_errors_that_is_not_blank_is_kept() {
        let text = "Video: OpenH264\nperiscope: the host went away\n\n  \n";
        assert_eq!(
            last_line(std::io::Cursor::new(text)),
            "periscope: the host went away"
        );
        assert_eq!(last_line(std::io::Cursor::new("")), "");
    }

    #[test]
    fn lines_that_are_not_utf8_are_read_and_reading_goes_on() {
        let bytes = b"bad \xff byte\r\nConnected to office\nlast".to_vec();
        let mut lines = Vec::new();
        each_line(std::io::Cursor::new(bytes), |line| {
            lines.push(line.to_string())
        });
        assert_eq!(lines, ["bad \u{fffd} byte", "Connected to office", "last"]);
    }

    #[test]
    fn the_dark_theme_parses_and_is_dark() {
        let set: ThemeSet = serde_json::from_str(THEMES).unwrap();
        let dark = set.themes.iter().find(|t| t.name == DARK_THEME).unwrap();
        assert_eq!(dark.mode, ThemeMode::Dark);
    }

    #[test]
    fn the_theme_choice_is_read_back_and_goes_round() {
        for choice in [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark] {
            assert_eq!(ThemeChoice::parse(choice.as_str()), choice);
        }
        assert_eq!(ThemeChoice::parse("dark\n"), ThemeChoice::Dark);
        assert_eq!(ThemeChoice::parse(""), ThemeChoice::System);
        assert_eq!(ThemeChoice::parse("purple"), ThemeChoice::System);
        let mut choice = ThemeChoice::System;
        for _ in 0..3 {
            choice = choice.next();
        }
        assert_eq!(choice, ThemeChoice::System);
    }
}
