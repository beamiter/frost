"""Private WebKitGTK window for one explicitly opened Codex HTML file.

Embedded in the host binary and run with isolated Python. No terminal bridge,
HTTP listener, saved browser profile or access to the user's browsing session.
"""
import os
from pathlib import Path
import stat
import sys
from urllib.parse import quote, unquote, urlsplit

ORIGIN = "preview://local/"
FORMATS = {
    ".html": "text/html", ".htm": "text/html", ".xhtml": "application/xhtml+xml",
    ".css": "text/css", ".js": "text/javascript", ".mjs": "text/javascript",
    ".json": "application/json", ".wasm": "application/wasm", ".svg": "image/svg+xml",
    ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".png": "image/png",
    ".gif": "image/gif", ".webp": "image/webp", ".avif": "image/avif",
    ".ico": "image/x-icon", ".woff2": "font/woff2", ".woff": "font/woff",
    ".ttf": "font/ttf", ".otf": "font/otf", ".mp4": "video/mp4", ".webm": "video/webm",
    ".mp3": "audio/mpeg", ".ogg": "audio/ogg", ".wav": "audio/wav",
    ".glb": "model/gltf-binary", ".gltf": "model/gltf+json", ".bin": "application/octet-stream",
}
POLICY = (
    "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; "
    "img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; "
    "connect-src 'self'; worker-src 'self' blob:; base-uri 'self'; form-action 'none'"
)


def local_asset(uri, entry=None):
    if not uri.startswith(ORIGIN):
        raise ValueError("outside preview")
    name = unquote(urlsplit(uri).path[1:], errors="strict")
    if name != entry and (
        any(not part or part.startswith(".") for part in name.split("/")) or "\\" in name
    ):
        raise ValueError("invalid asset path")
    path = Path(name)
    return path, FORMATS[path.suffix.lower()]


class AssetChanged(ValueError):
    """A regular file changed size while being served."""


def read_asset(root, relative):
    # Walk from the selected directory by descriptor. Never follow a page's
    # symlink out of the preview tree or block on a named pipe.
    flags = os.O_RDONLY | os.O_NOFOLLOW
    directory = os.open(root, flags | os.O_DIRECTORY)
    try:
        for part in relative.parts[:-1]:
            child = os.open(part, flags | os.O_DIRECTORY, dir_fd=directory)
            os.close(directory)
            directory = child
        fd = os.open(relative.name, flags | os.O_NONBLOCK, dir_fd=directory)
    finally:
        os.close(directory)
    with os.fdopen(fd, "rb") as stream:
        limit = 64 * 1024 * 1024
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("invalid resource")
        data = stream.read(info.st_size + 1)
        if len(data) != info.st_size:
            raise AssetChanged("resource changed during read")
        return data


# Use an isolated WebKit world. Only the current document's position crosses
# the reload, never a page script, a DOM reference or a persisted preference.
WORLD = "codex-local-reading-position"
CAPTURE = """
(() => {
    const position = {x: scrollX, y: scrollY};
    if (scrollY > 0) {
        const stack = document.elementsFromPoint(innerWidth / 2, innerHeight / 4);
        for (const element of stack) {
            if (!element.id || element.id.length > 512 ||
                element === document.body || element === document.documentElement ||
                /^(sticky|fixed)$/.test(getComputedStyle(element).position)) continue;
            if (document.getElementById(element.id) !== element) continue;
            position.id = element.id;
            position.top = element.getBoundingClientRect().top;
            break;
        }
    }
    return JSON.stringify(position);
})()
"""
RESTORE = """
const saved = JSON.parse(position);
const anchor = saved.id && document.getElementById(saved.id);
let top = saved.y;
if (anchor && anchor.getClientRects().length &&
    !/^(sticky|fixed)$/.test(getComputedStyle(anchor).position)) {
    top = scrollY + anchor.getBoundingClientRect().top - saved.top;
}
scrollTo({left: saved.x, top, behavior: "instant"});
"""


def document_uri(uri):
    # An in-page jump changes the address without starting a new load.
    # Preserve the query string and encoded '#' characters in filenames.
    return uri.partition("#")[0] if uri else uri


class LiveReload:
    """Monitor only assets the local reader successfully served for this page."""

    LIMIT = 128

    def __init__(self, root, reload_page, warn, gio, glib):
        self.root = root
        self.reload_page = reload_page
        self.warn = warn
        self.gio = gio
        self.glib = glib
        self.enabled = False
        self.page = None
        self.previous = set()
        self.files = set()
        self.overflow = False
        self.monitors = {}
        self.pending = None

    def reset(self, page=None):
        self.stop()
        page = document_uri(page)
        # Only the same document may recover a previously served path.
        # The old set grants no access and contributes no active monitors.
        self.previous = self.files if page and page == self.page else set()
        self.page = page
        self.files = set()
        self.overflow = False

    def read(self, relative):
        try:
            data = read_asset(self.root, relative)
        except (FileNotFoundError, AssetChanged):
            # An editor can move the original away before installing the
            # replacement. Wait for its next save event instead of polling.
            if relative in self.previous:
                self.served(relative)
            raise
        self.served(relative)
        return data

    def stop(self):
        if self.pending is not None:
            self.glib.source_remove(self.pending)
            self.pending = None
        monitors, self.monitors = self.monitors, {}
        for monitor in monitors.values():
            monitor.cancel()

    def enable(self, active):
        self.enabled = active
        if active:
            for relative in self.files:
                self.watch(relative)
            if self.overflow:
                self.warn("Live preview limit reached — use Reload for other files")
        else:
            self.stop()

    def served(self, relative):
        if relative in self.files:
            return
        if len(self.files) >= self.LIMIT:
            if self.enabled and not self.overflow:
                self.warn("Live preview limit reached — use Reload for other files")
            self.overflow = True
            return
        self.files.add(relative)
        if self.enabled:
            self.watch(relative)

    def watch(self, relative):
        if relative in self.monitors:
            return
        try:
            file = self.gio.File.new_for_path(str(self.root / relative))
            monitor = file.monitor_file(self.gio.FileMonitorFlags.NONE, None)
        except self.glib.Error:
            self.warn("Live preview unavailable for some files — use Reload")
            return
        self.monitors[relative] = monitor
        monitor.connect("changed", self.changed, relative)

    def changed(self, monitor, _file, _other, event, relative):
        if self.monitors.get(relative) is not monitor:
            return
        events = self.gio.FileMonitorEvent
        if event not in (events.CHANGED, events.CHANGES_DONE_HINT, events.CREATED):
            return
        # Editors may replace a file atomically or save several assets together.
        if self.pending is not None:
            self.glib.source_remove(self.pending)
        self.pending = self.glib.timeout_add(300, self.flush)

    def flush(self):
        self.pending = None
        self.reload_page()
        return False


def icon_button(icon, label, callback, *args):
    from gi.repository import Gtk

    button = Gtk.Button.new_from_icon_name(icon, Gtk.IconSize.BUTTON)
    button.set_tooltip_text(label)
    button.get_accessible().set_name(label)
    button.connect("clicked", callback, *args)
    return button


class PageZoom:
    """Use WebKit's page scale, shared by the header and keyboard in this window."""

    LEVELS = (30, 40, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300)

    def __init__(self, view):
        from gi.repository import Gtk

        self.view = view
        self.button = Gtk.MenuButton()
        self.button.set_tooltip_text("Page zoom (Ctrl++ / Ctrl+- / Ctrl+0)")
        self.button.set_focus_on_click(False)
        popover = Gtk.Popover()
        controls = Gtk.Box(spacing=6, margin=8)
        self.minus = icon_button("zoom-out-symbolic", "Zoom out (Ctrl+-)", lambda _: self.change(-1))
        self.plus = icon_button("zoom-in-symbolic", "Zoom in (Ctrl++)", lambda _: self.change(1))
        reset = Gtk.Button(label="Reset to 100%")
        reset.set_tooltip_text("Reset zoom (Ctrl+0)")
        reset.connect("clicked", lambda _: self.change(0))
        controls.add(self.minus)
        controls.add(reset)
        controls.add(self.plus)
        popover.add(controls)
        controls.show_all()
        self.button.set_popover(popover)
        view.connect("notify::zoom-level", self.sync)
        self.sync()

    def sync(self, *_):
        percent = round(self.view.get_zoom_level() * 100)
        self.button.set_label(f"{percent}%")
        self.button.get_accessible().set_name(f"Page zoom: {percent}%")
        self.minus.set_sensitive(percent > self.LEVELS[0])
        self.plus.set_sensitive(percent < self.LEVELS[-1])

    @classmethod
    def step(cls, percent, direction):
        # Step to a fixed percentage to avoid drift on repeated in/out pairs.
        if direction > 0:
            return next((v for v in cls.LEVELS if v > percent), cls.LEVELS[-1])
        if direction < 0:
            return next((v for v in reversed(cls.LEVELS) if v < percent), cls.LEVELS[0])
        return 100

    def change(self, direction):
        percent = round(self.view.get_zoom_level() * 100)
        self.view.set_zoom_level(self.step(percent, direction) / 100)


class PageFind:
    """Keep the query in GTK and search the rendered document through WebKit."""

    LIMIT = 1000

    def __init__(self, view):
        from gi.repository import Gdk, Gtk

        self.view = view
        self.controller = view.get_find_controller()
        self.query = ""
        self.selecting = False
        self.waiting = False
        self.bar = Gtk.SearchBar()
        self.bar.set_show_close_button(True)
        row = Gtk.Box(spacing=6)
        self.entry = Gtk.SearchEntry(placeholder_text="Find in page", width_chars=14)
        self.entry.get_accessible().set_name("Find in page")
        self.status = Gtk.Label(width_chars=14)
        row.add(self.entry)

        def option(label, help_text):
            button = Gtk.ToggleButton(label=label)
            button.set_tooltip_text(help_text)
            button.get_accessible().set_name(help_text)
            button.set_focus_on_click(False)
            button.connect("toggled", self.options_changed)
            row.add(button)
            return button

        self.match_case = option("Aa", "Match case (Ctrl+I)")
        self.word_starts = option("Ab…", "Match at word starts (Ctrl+B)")
        row.add(self.status)
        for icon, label, backwards in (
            ("go-up-symbolic", "Previous match (Shift+Enter)", True),
            ("go-down-symbolic", "Next match (Enter)", False),
        ):
            button = icon_button(icon, label, lambda _, reverse: self.step(reverse), backwards)
            button.set_focus_on_click(False)
            row.add(button)
        self.bar.add(row)
        self.bar.connect_entry(self.entry)
        self.bar.connect("notify::search-mode-enabled", self.visibility_changed)

        def shift_enter(_entry, event):
            if (event.keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter)
                    and event.state & Gdk.ModifierType.SHIFT_MASK):
                self.step(True)
                return True
            return False

        # GTK3 activates on plain Enter only. Let the IME handle keys first.
        self.entry.connect_after("key-press-event", shift_enter)
        self.entry.connect("activate", lambda _: self.step(False))
        self.entry.connect("next-match", lambda _: self.step(False))
        self.entry.connect("previous-match", lambda _: self.step(True))
        # Drop the old highlight and count immediately. SearchEntry coalesces
        # the actual WebKit requests until typing pauses.
        self.entry.connect("changed", lambda _: self.reset())
        self.entry.connect("search-changed", lambda _: self.search())
        self.controller.connect("found-text", self.result)
        self.controller.connect("failed-to-find-text", self.result)
        self.controller.connect("counted-matches", self.result, True)

    def show(self, *_):
        self.bar.set_search_mode(True)
        self.entry.grab_focus()
        self.entry.select_region(0, -1)

    def visibility_changed(self, bar, _prop):
        if not bar.get_search_mode():
            self.reset()
            self.view.grab_focus()

    def reset(self):
        if self.query:
            self.query = ""
            self.selecting = False
            self.controller.search_finish()
        pending = self.bar.get_search_mode() and self.entry.get_text()
        progress = "Waiting…" if self.waiting else "Searching…"
        self.status.set_text(progress if pending else "")

    def options_changed(self, _button):
        self.reset()
        self.search()

    def result(self, _controller, count=0, count_only=False):
        # A recount from Live can finish after the user has resumed navigating.
        if not self.query or self.query != self.entry.get_text() or count_only == self.selecting:
            return
        if count > self.LIMIT:
            label = f"{self.LIMIT}+ matches"
        elif count == 1:
            label = "1 match"
        else:
            label = f"{count} matches" if count else "No matches"
        self.status.set_text(label)

    def search(self, backwards=False, count_only=False):
        from gi.repository import WebKit2

        text = self.entry.get_text()
        if self.waiting or not text or not self.bar.get_search_mode():
            self.reset()
            return
        if text == self.query or self.view.is_loading():
            return
        self.query = text
        self.selecting = not count_only
        options = WebKit2.FindOptions.WRAP_AROUND
        if not self.match_case.get_active():
            options |= WebKit2.FindOptions.CASE_INSENSITIVE
        if self.word_starts.get_active():
            options |= WebKit2.FindOptions.AT_WORD_STARTS
        if backwards:
            options |= WebKit2.FindOptions.BACKWARDS
        if count_only:
            # Don't jump to the first match over Live's restored position.
            self.controller.count_matches(text, options, self.LIMIT)
        else:
            self.controller.search(text, options, self.LIMIT)

    def step(self, backwards):
        if not self.bar.get_search_mode():
            self.show()
        elif not self.selecting or self.entry.get_text() != self.query:
            # Enter can beat the delayed search-changed signal.
            self.reset()
            self.search(backwards)
        elif backwards:
            self.controller.search_previous()
        else:
            self.controller.search_next()


def browser(path):
    # Some desktops associate text/html with an editor. Ask for the default
    # web browser explicitly and pass the original file as one encoded URI.
    try:
        from gi.repository import Gio, GLib
    except ImportError:
        return False
    try:
        app = Gio.AppInfo.get_default_for_uri_scheme("https")
        return bool(app and app.launch_uris([path.as_uri()], None))
    except GLib.Error:
        return False


def preview(path):
    import gi
    gi.require_version("Gdk", "3.0")
    gi.require_version("Gtk", "3.0")
    gi.require_version("WebKit2", "4.1")
    gi.require_version("Soup", "3.0")
    from gi.repository import Gdk, Gio, GLib, Gtk, Soup, WebKit2

    if not Gtk.init_check()[0]:
        return False
    root = path.parent.resolve(strict=True)
    uri = ORIGIN + quote(path.name, safe="")
    context = WebKit2.WebContext.new_ephemeral()
    manager = context.get_security_manager()
    manager.register_uri_scheme_as_secure("preview")
    manager.register_uri_scheme_as_cors_enabled("preview")
    window = Gtk.Window()
    window.set_default_size(1120, 760)
    window.set_position(Gtk.WindowPosition.CENTER)
    header = Gtk.HeaderBar(title=path.name, subtitle="Local web preview", show_close_button=True)
    window.set_titlebar(header)
    view = WebKit2.WebView.new_with_context(context)
    settings = view.get_settings()
    settings.set_default_charset("UTF-8")
    settings.set_enable_webgl(True)
    settings.set_javascript_can_open_windows_automatically(False)
    settings.set_javascript_can_access_clipboard(False)
    if hasattr(settings, "set_enable_webrtc"):
        settings.set_enable_webrtc(False)
    settings.set_allow_file_access_from_file_urls(False)
    settings.set_allow_universal_access_from_file_urls(False)
    find = PageFind(view)
    content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    content.pack_start(find.bar, False, False, 0)
    content.pack_start(view, True, True, 0)
    window.add(content)
    revision = 0
    saved = None

    def reload_on_save():
        nonlocal revision
        revision += 1
        token, page = revision, view.get_uri()
        if (saved or view.is_loading() or not hasattr(view, "evaluate_javascript")
                or not hasattr(view, "call_async_javascript_function")):
            view.reload_bypass_cache()
            return

        def captured(web, result):
            nonlocal saved
            if token != revision or not live.enabled or web.get_uri() != page:
                return
            try:
                value = web.evaluate_javascript_finish(result)
                if value.is_string():
                    saved = (page, value.to_string())
            except GLib.Error:
                pass  # WebKit still has its normal scroll restoration.
            web.reload_bypass_cache()

        view.evaluate_javascript(CAPTURE, -1, WORLD, None, None, captured)

    live = LiveReload(root, reload_on_save, header.set_subtitle, Gio, GLib)

    waiting_for_page = False

    def serve(request):
        nonlocal waiting_for_page
        relative = None
        try:
            relative, mime = local_asset(request.get_uri(), path.name)
            data = live.read(relative)
            status = 200
        except (ValueError, KeyError, OSError):
            status, mime, data = 404, "text/plain", b"Local resource unavailable"
            if document_uri(request.get_uri()) == document_uri(view.get_uri()):
                waiting_for_page = relative in live.monitors
                header.set_subtitle("Waiting for page to be saved…" if waiting_for_page
                                    else "Cannot read page — try the system browser")
        stream = Gio.MemoryInputStream.new_from_bytes(GLib.Bytes.new(data))
        response = WebKit2.URISchemeResponse.new(stream, len(data))
        response.set_status(status, None)
        response.set_content_type(mime)
        headers = Soup.MessageHeaders.new(Soup.MessageHeadersType.RESPONSE)
        headers.replace("Content-Type", mime)
        headers.append("Content-Security-Policy", POLICY)
        headers.append("Cache-Control", "no-store")
        headers.append("X-Content-Type-Options", "nosniff")
        response.set_http_headers(headers)
        request.finish_with_response(response)

    def decide(_view, decision, kind):
        if kind == WebKit2.PolicyDecisionType.RESPONSE:
            if decision.is_mime_type_supported():
                return False
        elif kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            target = decision.get_navigation_action().get_request().get_uri()
            if target.startswith(ORIGIN):
                return False
        decision.ignore()
        header.set_subtitle("Local preview only — use the browser for external pages")
        return True

    def open_browser(*_):
        if not browser(path):
            try:
                Gio.AppInfo.launch_default_for_uri(path.as_uri(), None)
            except GLib.Error:
                header.set_subtitle("Could not launch the system browser")

    def add_button(icon, label, callback, end=False):
        button = icon_button(icon, label, callback)
        (header.pack_end if end else header.pack_start)(button)
        return button

    back = add_button("go-previous-symbolic", "Back (Alt+Left)", lambda _: view.go_back())
    forward = add_button("go-next-symbolic", "Forward (Alt+Right)", lambda _: view.go_forward())
    add_button("view-refresh-symbolic", "Reload (Ctrl+R)", lambda _: view.reload_bypass_cache())
    add_button("edit-find-symbolic", "Find in page (Ctrl+F)", find.show)
    toggle = Gtk.ToggleButton(label="Live")
    toggle.set_tooltip_text("Reload on save (Ctrl+Shift+R)")
    toggle.set_focus_on_click(False)

    def toggle_live(button):
        nonlocal revision, saved
        revision += 1
        saved = None
        header.set_subtitle("Local web preview")
        live.enable(button.get_active())
        if not find.bar.get_search_mode():
            view.grab_focus()

    toggle.connect("toggled", toggle_live)
    toggle.set_active(True)
    header.pack_start(toggle)
    external = add_button("web-browser-symbolic", "Open original file in browser (Ctrl+O)", open_browser, True)
    external.set_label("Open in browser")
    external.set_always_show_image(True)
    zoom = PageZoom(view)
    header.pack_end(zoom.button)

    def adapt_header(_window, event):
        # Keep one-click access to the browser when the title needs more room.
        label = "Open in browser" if event.width >= 760 else ""
        if external.get_label() != label:
            external.set_label(label)

    window.connect("configure-event", adapt_header)

    def update_history(*_):
        back.set_sensitive(view.can_go_back())
        forward.set_sensitive(view.can_go_forward())

    def loading(_view, event):
        nonlocal revision, saved, waiting_for_page
        if event == WebKit2.LoadEvent.STARTED:
            revision += 1
            find.reset()
            if saved and saved[0] != view.get_uri():
                saved = None
            waiting_for_page = False
            live.reset(view.get_uri())
            header.set_subtitle("Local web preview")
        elif event == WebKit2.LoadEvent.COMMITTED:
            try:
                current, _ = local_asset(view.get_uri(), path.name)
                header.set_title(str(current))
            except (ValueError, KeyError):
                header.set_title(path.name)
        elif event == WebKit2.LoadEvent.FINISHED:
            live.previous.clear()
            # Keep accepting edits without searching the transient 404 text.
            find.waiting = waiting_for_page
            find.search(count_only=True)
            # Do not replace a saved reading anchor with the 404 page origin.
            if not saved or waiting_for_page:
                return
            page, position = saved
            saved = None
            if live.enabled and view.get_uri() == page:
                # IDs may contain quotes and Unicode. Pass them as data, never code.
                args = GLib.Variant("a{sv}", {"position": GLib.Variant("s", position)})
                view.call_async_javascript_function(RESTORE, -1, args, WORLD, None, None, None)

    def key(_window, event):
        if event.keyval == Gdk.KEY_Escape:
            if zoom.button.get_active():
                zoom.button.set_active(False)
            elif find.bar.get_search_mode():
                find.bar.set_search_mode(False)
            else:
                window.destroy()
        elif event.keyval == Gdk.KEY_F3:
            find.step(bool(event.state & Gdk.ModifierType.SHIFT_MASK))
        elif event.keyval == Gdk.KEY_F5:
            view.reload_bypass_cache()
        elif event.state & Gdk.ModifierType.MOD1_MASK and event.keyval == Gdk.KEY_Left:
            if view.can_go_back():
                view.go_back()
        elif event.state & Gdk.ModifierType.MOD1_MASK and event.keyval == Gdk.KEY_Right:
            if view.can_go_forward():
                view.go_forward()
        elif event.state & Gdk.ModifierType.CONTROL_MASK:
            k = Gdk.keyval_to_lower(event.keyval)
            if k == Gdk.KEY_w:
                window.destroy()
            elif k == Gdk.KEY_f:
                find.show()
            elif (k in (Gdk.KEY_i, Gdk.KEY_b) and find.bar.get_search_mode()
                  and event.state & Gtk.accelerator_get_default_mod_mask() == Gdk.ModifierType.CONTROL_MASK):
                button = find.match_case if k == Gdk.KEY_i else find.word_starts
                button.set_active(not button.get_active())
            elif k == Gdk.KEY_r and event.state & Gdk.ModifierType.SHIFT_MASK:
                toggle.set_active(not toggle.get_active())
            elif k == Gdk.KEY_r:
                view.reload_bypass_cache()
            elif k == Gdk.KEY_o:
                open_browser()
            elif event.state & (Gdk.ModifierType.MOD1_MASK | Gdk.ModifierType.SUPER_MASK):
                return False
            elif k in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_KP_Add, Gdk.KEY_KP_Equal):
                zoom.change(1)
            elif k in (Gdk.KEY_minus, Gdk.KEY_KP_Subtract):
                zoom.change(-1)
            elif k in (Gdk.KEY_0, Gdk.KEY_KP_0):
                zoom.change(0)
            else:
                return False
        else:
            return False
        return True

    context.register_uri_scheme("preview", serve)
    context.connect("download-started", lambda _, download: download.cancel())
    view.connect("decide-policy", decide)
    view.connect("permission-request", lambda _, permission: permission.deny() or True)
    view.connect("run-file-chooser", lambda _, request: request.cancel() or True)
    update_history()
    view.get_back_forward_list().connect("changed", update_history)
    view.connect("load-changed", loading)
    view.connect("web-process-terminated", lambda *_: header.set_subtitle("Page stopped — reload or open in browser"))
    window.connect("key-press-event", key)
    window.connect("destroy", lambda *_: live.enable(False))
    window.connect("destroy", Gtk.main_quit)
    window.show_all()
    view.grab_focus()
    view.load_uri(uri)
    Gtk.main()
    return True


def main():
    if len(sys.argv) != 2:
        return 1
    path = Path(sys.argv[1])
    if not path.is_absolute() or path.suffix.lower() not in (".html", ".htm", ".xhtml") or not path.is_file():
        return 1
    try:
        if preview(path):
            return 0
    except (ImportError, ValueError, AttributeError, OSError, RuntimeError, TypeError):
        pass
    if browser(path):
        return 0
    os.execlp("xdg-open", "xdg-open", str(path))


if __name__ == "__main__":
    sys.exit(main())
