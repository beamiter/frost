#!/usr/bin/env python3
"""Test the embedded viewer, optionally with a real WebKitGTK window.

CODEX_TEST_WEBKIT=1 xvfb-run -a /usr/bin/python3 -I scripts/test-codex-html-preview.py
"""
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import Mock, patch
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[1]
if (ROOT / "src-tauri").is_dir():
    ROOT /= "src-tauri"
spec = importlib.util.spec_from_file_location("viewer", ROOT / "src/codex_preview/html_preview.py")
viewer = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(viewer)


def previews():
    from gi.repository import Gtk, WebKit2

    for window in Gtk.Window.list_toplevels():
        content = window.get_child()
        if isinstance(content, Gtk.Box):
            for child in content.get_children():
                if isinstance(child, WebKit2.WebView):
                    yield window, child


def press(window, keyval, state=0, target=None):
    from gi.repository import Gdk

    target = target or window
    event = Gdk.Event.new(Gdk.EventType.KEY_PRESS)
    event.set_device(window.get_display().get_default_seat().get_keyboard())
    event.window = target.get_window()
    event.keyval = keyval
    event.state = state
    return target.emit("key-press-event", event)


class HtmlPreview(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.page = self.root / "天文 100% #1 '图'.HTML"
        self.page.write_bytes(b"<h1>Preview</h1>")

    def test_local_files_and_mime_types(self):
        for name, mime in [
            (self.page.name, "text/html"),
            ("页.xhtml", "application/xhtml+xml"),
            ("资源/样式 #1%.css", "text/css"),
            ("assets/chart.mjs", "text/javascript"),
            ("data.json", "application/json"),
            ("images/景色.svg", "image/svg+xml"),
        ]:
            with self.subTest(name=name):
                relative, kind = viewer.local_asset(viewer.ORIGIN + quote(name) + "?v=1#title")
                self.assertEqual((relative, kind), (Path(name), mime))
                path = self.root / name
                path.parent.mkdir(exist_ok=True)
                path.write_bytes(b"first")
                self.assertEqual(viewer.read_asset(self.root, relative), b"first")
                path.write_bytes(b"next")
                self.assertEqual(viewer.read_asset(self.root, relative), b"next")

    def test_only_the_selected_page_can_be_hidden(self):
        uri = viewer.ORIGIN + ".draft.html"
        self.assertEqual(viewer.local_asset(uri, ".draft.html")[0], Path(".draft.html"))
        with self.assertRaises(ValueError):
            viewer.local_asset(uri, "index.html")

    def test_reject_outside_or_unsupported_assets(self):
        for name in [
            "../a.js", "%2e%2e/a.js", "a/%2Ftest.css", "%2Ffile.js", ".config/app.json",
            "dir%5Cfile.js", "file.txt", "a/%ff.js", "",
        ]:
            with self.subTest(name=name), self.assertRaises((ValueError, KeyError)):
                viewer.local_asset(viewer.ORIGIN + name)
        for uri in ["file:///tmp/index.html", "https://example.invalid/", "preview://other/x.js"]:
            with self.subTest(uri=uri), self.assertRaises(ValueError):
                viewer.local_asset(uri)

    def test_reject_symlinks_pipes_and_oversized_files(self):
        (self.root / "link.js").symlink_to(self.page)
        (self.root / "dir").symlink_to(self.root)
        os.mkfifo(self.root / "pipe.js")
        with (self.root / "large.png").open("wb") as stream:
            stream.truncate(64 * 1024 * 1024 + 1)
        for path in ["link.js", "dir/link.js", "pipe.js", "large.png"]:
            with self.subTest(path=path), self.assertRaises((ValueError, OSError)):
                viewer.read_asset(self.root, Path(path))

    def test_launch_order_and_no_fallback_after_normal_close(self):
        with patch.object(sys, "argv", ["-c", str(self.page)]), \
                patch.object(viewer, "preview", return_value=True) as preview, \
                patch.object(viewer, "browser", return_value=True) as browser, \
                patch.object(os, "execlp") as desktop:
            self.assertEqual(viewer.main(), 0)
            preview.assert_called_once_with(self.page)
            browser.assert_not_called()
            preview.side_effect = ImportError
            self.assertEqual(viewer.main(), 0)
            browser.assert_called_once_with(self.page)
            desktop.assert_not_called()
            browser.return_value = False
            viewer.main()
            desktop.assert_called_once_with("xdg-open", "xdg-open", str(self.page))

    def test_invalid_page_never_launches(self):
        with patch.object(viewer, "preview") as preview, patch.object(viewer, "browser") as browser:
            for path in ["relative.html", self.root, self.root / "missing.htm", Path(__file__)]:
                with patch.object(sys, "argv", ["-c", str(path)]):
                    self.assertEqual(viewer.main(), 1)
            preview.assert_not_called()
            browser.assert_not_called()

    def test_live_reload_is_bounded_and_cancels_pending_work(self):
        gio, glib, refresh, warn = Mock(), Mock(), Mock(), Mock()
        monitor = gio.File.new_for_path.return_value.monitor_file.return_value
        live = viewer.LiveReload(self.root, refresh, warn, gio, glib)
        live.LIMIT = 1
        relative = Path("a.css")
        live.served(relative)
        gio.File.new_for_path.assert_not_called()
        live.enable(True)
        live.served(relative)
        live.served(Path("other.js"))
        gio.File.new_for_path.assert_called_once_with(str(self.root / relative))
        warn.assert_called_once()
        changed = gio.FileMonitorEvent.CHANGED
        live.changed(monitor, None, None, changed, relative)
        live.changed(monitor, None, None, changed, relative)
        glib.source_remove.assert_called_once_with(glib.timeout_add.return_value)
        self.assertFalse(live.flush())
        refresh.assert_called_once()
        live.changed(monitor, None, None, changed, relative)
        live.enable(False)
        monitor.cancel.assert_called_once()
        self.assertIsNone(live.pending)
        self.assertEqual(glib.source_remove.call_count, 2)
        live.changed(monitor, None, None, changed, relative)
        self.assertIsNone(live.pending)
        live.enable(True)
        live.reset()
        self.assertFalse(live.files)
        self.assertFalse(live.monitors)

    def test_live_recovery_only_tracks_known_paths_requested_by_the_same_page(self):
        gio, glib = Mock(), Mock()
        live = viewer.LiveReload(self.root, Mock(), Mock(), gio, glib)
        live.enable(True)
        live.reset("doc")
        asset = Path("chart.css")
        other = Path("old.js")
        for relative in (asset, other):
            (self.root / relative).write_bytes(b"original")
            self.assertEqual(live.read(relative), b"original")
        (self.root / asset).unlink()
        live.reset("doc")
        for relative in (asset, Path("never-served.css")):
            with self.assertRaises(FileNotFoundError):
                live.read(relative)
        self.assertEqual(set(live.monitors), {asset})
        glib.timeout_add.assert_not_called()
        live.enable(False)
        self.assertFalse(live.monitors)
        live.enable(True)
        self.assertEqual(set(live.monitors), {asset})
        live.reset("different")
        with self.assertRaises(FileNotFoundError):
            live.read(asset)
        self.assertFalse(live.monitors)

        # A previously served file replaced by a symlink still fails closed.
        (self.root / asset).write_bytes(b"recovered")
        self.assertEqual(live.read(asset), b"recovered")
        live.reset("different")
        (self.root / asset).unlink()
        (self.root / asset).symlink_to(self.page)
        with self.assertRaises(OSError):
            live.read(asset)
        self.assertFalse(live.monitors)

    def test_live_recovery_ignores_only_the_fragment(self):
        live = viewer.LiveReload(self.root, Mock(), Mock(), Mock(), Mock())
        uri = viewer.ORIGIN + "a%23b.html?mode=full"
        self.assertEqual(viewer.document_uri(uri + "#one"), uri)
        self.assertEqual(viewer.document_uri(uri), uri)
        live.reset(uri + "#one")
        asset = Path("chart.css")
        live.served(asset)
        live.reset(uri + "#two")
        self.assertEqual(live.previous, {asset})
        live.served(asset)
        live.reset(uri.replace("full", "compact") + "#two")
        self.assertFalse(live.previous)

    def test_zoom_steps_are_reversible_and_bounded(self):
        step = viewer.PageZoom.step
        self.assertEqual(step(30, -1), 30)
        self.assertEqual(step(300, 1), 300)
        for low, high in zip(viewer.PageZoom.LEVELS, viewer.PageZoom.LEVELS[1:]):
            self.assertEqual(step(low, 1), high)
            self.assertEqual(step(high, -1), low)
            self.assertEqual(step(high, 0), 100)
        # If WebKit reports an intermediate scale, find its adjacent levels.
        self.assertEqual((step(115, -1), step(115, 1)), (110, 125))

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_zoom_controls_shortcuts_and_live_reload(self):
        from gi.repository import GLib

        self.page.write_text("<!doctype html><title>before</title>Preview")
        deadline = time.monotonic() + 15
        steps, errors = [], []

        def check_page():
            from gi.repository import Gdk, Gtk

            window, view = next(previews())
            if time.monotonic() >= deadline:
                window.destroy()
                return False
            if view.is_loading():
                return True
            try:
                buttons = window.get_titlebar().get_children()
                menu = next(b for b in buttons if isinstance(b, Gtk.MenuButton))
                minus, reset, plus = menu.get_popover().get_child().get_children()
                ctrl = Gdk.ModifierType.CONTROL_MASK
                if not steps and view.get_title() == "before":
                    self.assertEqual(menu.get_label(), "100%")
                    press(window, Gdk.KEY_equal, ctrl)
                    press(window, Gdk.KEY_KP_Add, ctrl)
                    self.assertAlmostEqual(view.get_zoom_level(), 1.25)
                    self.assertEqual(menu.get_label(), "125%")
                    press(window, Gdk.KEY_KP_Subtract, ctrl)
                    self.assertEqual(menu.get_label(), "110%")
                    press(window, Gdk.KEY_0, ctrl)
                    self.assertEqual(menu.get_label(), "100%")
                    window.resize(680, 480)
                    steps.append("keys")
                elif steps == ["keys"] and window.get_size().width < 760:
                    external = next(b for b in buttons if b.get_tooltip_text()
                                    and "Open original" in b.get_tooltip_text())
                    self.assertTrue(external.get_image().get_visible())
                    self.assertEqual(external.get_label(), "")
                    self.assertTrue(menu.get_mapped())
                    menu.set_active(True)
                    view.set_zoom_level(3)
                    self.assertFalse(plus.get_sensitive())
                    view.set_zoom_level(.3)
                    self.assertFalse(minus.get_sensitive())
                    reset.clicked()
                    self.assertEqual(menu.get_label(), "100%")
                    plus.clicked()
                    self.assertEqual(menu.get_label(), "110%")
                    press(window, Gdk.KEY_Escape)
                    self.assertFalse(menu.get_active())
                    self.page.write_text("<!doctype html><title>after</title>Updated")
                    steps.append("menu")
                elif view.get_title() == "after":
                    self.assertAlmostEqual(view.get_zoom_level(), 1.1)
                    self.assertEqual(menu.get_label(), "110%")
                    press(window, Gdk.KEY_KP_0, ctrl)
                    self.assertEqual(view.get_zoom_level(), 1.0)
                    steps.append("live")
                    window.destroy()
                    return False
            except Exception as exc:
                errors.append(exc)
                window.destroy()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        if errors:
            raise errors[0]
        self.assertEqual(steps, ["keys", "menu", "live"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_updates_keep_scroll_and_follow_atomic_saves(self):
        from gi.repository import GLib

        css = self.root / "theme.css"
        css.write_text("body { color: rgb(1, 2, 3) }")
        self.page.write_text(
            '<!doctype html><link rel="stylesheet" href="theme.css?v=1">'
            '<body style="height:4000px"><script>'
            'const color = getComputedStyle(document.body).color;'
            'if (color === "rgb(1, 2, 3)") scrollTo(0, 900);'
            'setTimeout(() => document.title = color + "/" + scrollY, 450);'
            '</script></body>'
        )
        deadline = time.monotonic() + 15
        titles = []
        saved = 0

        def check_page():
            nonlocal saved
            from gi.repository import Gtk

            for window, view in previews():
                title = view.get_title()
                if title and title.startswith("rgb(") and title not in titles:
                    titles.append(title)
                if not saved and title == "rgb(1, 2, 3)/900":
                    for button in window.get_titlebar().get_children():
                        if isinstance(button, Gtk.ToggleButton) and button.get_label() == "Live":
                            if not button.get_active():
                                window.destroy()
                                return False
                            saved = 1
                            temp = css.with_suffix(".tmp")
                            temp.write_text("body { color: rgb(11, 22, 33) }")
                            temp.replace(css)
                if saved == 1 and title == "rgb(11, 22, 33)/900":
                    saved = 2
                    self.page.write_text(self.page.read_text().replace(
                        "const color = getComputedStyle(document.body).color;",
                        "const color = 'rgb(7, 8, 9)';"
                    ))
                if len(titles) == 3 or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertEqual(titles, ["rgb(1, 2, 3)/900", "rgb(11, 22, 33)/900", "rgb(7, 8, 9)/900"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_recovers_reading_position_when_page_is_restored_after_reload(self):
        from gi.repository import GLib

        css = self.root / "style.css"
        css.write_text("body { color: navy }")
        self.page.write_text(
            '<!doctype html><link rel="stylesheet" href="style.css">'
            '<body style="margin:0;height:4000px"><a href="#section"></a>'
            '<div style="height:900px"></div><section id="section">Reading</section>'
            '<script>onload = () => {document.querySelector("a").click();'
            'setTimeout(() => document.title = "before/" + scrollY, 300);};</script>'
        )
        deadline = time.monotonic() + 15
        steps, errors = [], []
        waiting = None

        def check_page():
            nonlocal waiting
            window, view = next(previews())
            now = time.monotonic()
            if now >= deadline:
                window.destroy()
                return False
            if view.is_loading():
                return True
            try:
                subtitle = window.get_titlebar().get_subtitle()
                if not steps and view.get_title() == "before/900":
                    self.assertTrue(view.get_uri().endswith("#section"))
                    # Saving a dependency while the main file is missing
                    # triggers a real reload during the editor's save gap.
                    self.page.rename(self.root / "backup")
                    css.write_text("body { color: green }")
                    steps.append("moved")
                elif steps == ["moved"] and subtitle.startswith("Waiting for page"):
                    waiting = now
                    steps.append("waiting")
                elif waiting and steps[-1] == "waiting" and now - waiting > 0.6:
                    temp = self.root / "replacement.tmp"
                    temp.write_text(
                        '<!doctype html><body style="height:4000px">'
                        '<script>history.scrollRestoration = "manual";'
                        'setTimeout(() => document.title = "after/" + scrollY, 450);</script>'
                    )
                    temp.replace(self.page)
                    steps.append("restored")
                elif steps and steps[-1] == "restored" and view.get_title() == "after/900":
                    self.assertEqual(subtitle, "Local web preview")
                    steps.append("resumed")
                    window.destroy()
                    return False
            except Exception as error:
                errors.append(error)
                window.destroy()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        if errors:
            raise errors[0]
        self.assertEqual(steps, ["moved", "waiting", "restored", "resumed"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_reading_anchor_survives_insertions_above_it_and_live_can_pause(self):
        from gi.repository import GLib

        def write_page(height):
            self.page.write_text(
                '<!doctype html><body style="margin:0">'
                f'<div style="height:{height}px"></div>'
                '<section id="章节 &quot;A&quot;" style="height:3000px">Reading</section>'
                '<script>history.scrollRestoration = "manual";'
                f'const height = {height};'
                'if (height === 800) scrollTo(0, 900);'
                'setTimeout(() => document.title = height + "/" + scrollY, 450);'
                '</script></body>'
            )

        write_page(800)
        deadline = time.monotonic() + 15
        titles = []
        paused = None

        def check_page():
            nonlocal paused
            from gi.repository import Gtk

            for window, view in previews():
                title = view.get_title()
                if title and title[:1].isdigit() and title not in titles:
                    titles.append(title)
                    if title == "800/900":
                        write_page(1100)
                    elif title == "1100/1200":
                        for button in window.get_titlebar().get_children():
                            if isinstance(button, Gtk.ToggleButton) and button.get_label() == "Live":
                                button.set_active(False)
                                paused = time.monotonic()
                                write_page(1400)
                if (paused and time.monotonic() - paused > 1.4) or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertIsNotNone(paused, titles)
        self.assertEqual(titles, ["800/900", "1100/1200"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_find_navigates_keeps_focus_and_recounts_on_save(self):
        from gi.repository import GLib

        self.page.write_text(
            '<!doctype html><body style="height:6000px">中文Alpha'
            '<p style="margin-top:2000px">中文ALPHA</p>'
            '<p style="margin-top:2000px">中文alpha</p>'
            '<script>setInterval(() => document.title = String(scrollY), 60)</script>'
        )
        deadline = time.monotonic() + 15
        steps = []
        entry = status = None

        def check_page():
            nonlocal entry, status
            from gi.repository import Gdk, Gtk

            if time.monotonic() >= deadline:
                for window, _ in previews():
                    window.destroy()
                return False

            for window, view in previews():
                if view.is_loading() or not (view.get_title() or "").isdigit():
                    continue
                top = int(view.get_title())
                if not steps:
                    press(window, Gdk.KEY_f, Gdk.ModifierType.CONTROL_MASK)
                    entry = window.get_focus()
                    if not isinstance(entry, Gtk.SearchEntry):
                        continue
                    status = next(c for c in entry.get_parent().get_children() if isinstance(c, Gtk.Label))
                    entry.set_text("中文alpha")
                    steps.append("opened")
                elif steps[-1] == "opened" and status.get_text() == "3 matches":
                    entry.emit("activate")
                    steps.append("next")
                elif steps[-1] == "next" and 1000 < top < 3000:
                    press(window, Gdk.KEY_Return, Gdk.ModifierType.SHIFT_MASK, entry)
                    steps.append("previous")
                elif steps[-1] == "previous" and top < 100:
                    press(window, Gdk.KEY_F3, Gdk.ModifierType.SHIFT_MASK)
                    steps.append("wrapped")
                elif steps[-1] == "wrapped" and top > 3000:
                    self.page.write_text(self.page.read_text() + "<p>中文alpha</p>")
                    steps.append("saved")
                elif steps[-1] == "saved" and status.get_text() == "4 matches" and top > 3000:
                    if window.get_focus() is entry and entry.get_text() == "中文alpha":
                        entry.set_text("missing")
                        steps.append("retained")
                elif steps[-1] == "retained" and status.get_text() == "No matches":
                    press(window, Gdk.KEY_Escape)
                    if window.get_focus() is view and not status.get_text():
                        steps.append("dismissed")
                        press(window, Gdk.KEY_Escape)
                        return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertEqual(steps, ["opened", "next", "previous", "wrapped", "saved", "retained", "dismissed"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_find_options_combine_and_survive_live_reload(self):
        from gi.repository import GLib

        self.page.write_text("<!doctype html><title>before</title>Alpha alpha alphabet xalpha xaLPHa")
        deadline = time.monotonic() + 15
        steps, errors = [], []
        entry = status = case = starts = None

        def check_page():
            nonlocal entry, status, case, starts
            from gi.repository import Gdk, Gtk

            window, view = next(previews())
            if time.monotonic() >= deadline:
                window.destroy()
                return False
            if view.is_loading():
                return True
            try:
                ctrl = Gdk.ModifierType.CONTROL_MASK
                stage = steps[-1] if steps else None
                if not stage and view.get_title() == "before":
                    window.resize(680, 480)
                    press(window, Gdk.KEY_f, ctrl)
                    entry = window.get_focus()
                    self.assertIsInstance(entry, Gtk.SearchEntry)
                    row = entry.get_parent().get_children()
                    case, starts = [c for c in row if isinstance(c, Gtk.ToggleButton)]
                    status = next(c for c in row if isinstance(c, Gtk.Label))
                    self.assertFalse(case.get_active() or starts.get_active())
                    entry.set_text("alpha")
                    steps.append("opened")
                elif stage == "opened" and status.get_text() == "5 matches":
                    self.assertLess(window.get_size().width, 760)
                    self.assertTrue(case.get_mapped() and starts.get_mapped())
                    press(window, Gdk.KEY_i, ctrl)
                    self.assertTrue(case.get_active())
                    steps.append("case")
                elif stage == "case" and status.get_text() == "3 matches":
                    press(window, Gdk.KEY_b, ctrl)
                    self.assertTrue(starts.get_active())
                    steps.append("starts")
                elif stage == "starts" and status.get_text() == "2 matches":
                    self.page.write_text(
                        "<!doctype html><title>after</title>Alpha alpha alphabet xalpha xaLPHa alpha xalpha"
                    )
                    steps.append("saved")
                elif stage == "saved" and view.get_title() == "after" and status.get_text() == "3 matches":
                    self.assertIs(window.get_focus(), entry)
                    self.assertTrue(case.get_active() and starts.get_active())
                    case.clicked()
                    steps.append("clicked")
                elif stage == "clicked" and status.get_text() == "4 matches":
                    starts.clicked()
                    entry.set_text("absent")
                    self.assertEqual(status.get_text(), "Searching…")
                    entry.emit("activate")  # Do not wait for the delayed search signal.
                    steps.append("edited")
                elif stage == "edited" and status.get_text() == "No matches":
                    self.assertIs(window.get_focus(), entry)
                    entry.set_text("")
                    self.assertEqual(status.get_text(), "")
                    steps.append("cleared")
                    press(window, Gdk.KEY_Escape)
                    press(window, Gdk.KEY_i, ctrl)
                elif stage == "cleared":
                    self.assertIs(window.get_focus(), view)
                    self.assertFalse(case.get_active())
                    window.destroy()
                    return False
            except Exception as exc:
                errors.append(exc)
                window.destroy()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        if errors:
            raise errors[0]
        self.assertEqual(steps, ["opened", "case", "starts", "saved", "clicked", "edited", "cleared"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_find_edits_during_save_gap_apply_only_to_the_recovered_page(self):
        from gi.repository import GLib

        css = self.root / "main.css"
        css.write_text("body { color: navy }")
        self.page.write_text(
            '<title>before</title><link rel="stylesheet" href="main.css">Alpha alpha xAlpha'
        )
        deadline = time.monotonic() + 15
        steps, errors = [], []
        entry = status = case = starts = edited = None

        def check_page():
            nonlocal entry, status, case, starts, edited
            from gi.repository import Gdk, Gtk

            window, view = next(previews())
            now = time.monotonic()
            if now >= deadline:
                window.destroy()
                return False
            if view.is_loading():
                return True
            try:
                stage = steps[-1] if steps else None
                if not stage and view.get_title() == "before":
                    ctrl = Gdk.ModifierType.CONTROL_MASK
                    press(window, Gdk.KEY_f, ctrl)
                    entry = window.get_focus()
                    row = entry.get_parent().get_children()
                    status = next(c for c in row if isinstance(c, Gtk.Label))
                    case, starts = [c for c in row if isinstance(c, Gtk.ToggleButton)]
                    press(window, Gdk.KEY_i, ctrl)
                    press(window, Gdk.KEY_b, ctrl)
                    entry.set_text("Alpha")
                    steps.append("opened")
                elif stage == "opened" and status.get_text() == "1 match":
                    self.page.unlink()
                    css.write_text("body { color: green }")
                    steps.append("moved")
                elif stage == "moved" and window.get_titlebar().get_subtitle().startswith("Waiting"):
                    self.assertIs(window.get_focus(), entry)
                    self.assertEqual(entry.get_text(), "Alpha")
                    # "Local" also appears on the transient failure page.
                    entry.set_text("Local")
                    entry.emit("activate")
                    edited = now
                    steps.append("edited")
                elif stage == "edited" and now - edited > 0.6:
                    self.assertEqual(status.get_text(), "Waiting…")
                    self.page.write_text("<title>after</title>Local local Locally xLocal")
                    steps.append("restored")
                elif stage == "restored" and view.get_title() == "after" and status.get_text() == "2 matches":
                    self.assertIs(window.get_focus(), entry)
                    self.assertEqual(entry.get_text(), "Local")
                    self.assertTrue(case.get_active() and starts.get_active())
                    steps.append("recounted")
                    window.destroy()
                    return False
            except Exception as error:
                errors.append(error)
                window.destroy()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        if errors:
            raise errors[0]
        self.assertEqual(steps, ["opened", "moved", "edited", "restored", "recounted"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_webkit_renders_local_styles_scripts_and_utf8(self):
        from gi.repository import GLib

        # Deliberately omit charset. The external script must see both the
        # original UTF-8 title and a style supplied by the custom URI scheme.
        self.page.write_text(
            '<!doctype html><title>测试</title><link rel="stylesheet" href="chart.css">'
            '<body><script src="chart.js"></script>', encoding="utf-8"
        )
        (self.root / "chart.css").write_text("body { color: rgb(15, 66, 88) }")
        (self.root / "chart.js").write_text(
            "document.title += getComputedStyle(document.body).color"
        )
        expected = "测试rgb(15, 66, 88)"
        deadline = time.monotonic() + 15
        titles = []

        def check_page():
            from gi.repository import Gtk

            for window, view in previews():
                titles.append(view.get_title())
                if titles[-1] == expected or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            if time.monotonic() >= deadline:
                Gtk.main_quit()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertIn(expected, titles)


if __name__ == "__main__":
    unittest.main()
