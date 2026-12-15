#!/usr/bin/env python3
"""Run Frost's task and catalog subscription branches with a controlled clock."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]

FIXTURE = r'''
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
enum Timer { Tasks, Catalog, Wake }

// An event-driven wake has no polling interval. Keep it distinct from
// both periodic subscriptions in the controlled-clock fixture.
struct WorkspaceWake;
impl WorkspaceWake {
    fn subscription(&self) -> (Timer, Duration) { (Timer::Wake, Duration::ZERO) }
}

enum Message {
    TaskTick(Instant),
    AgentSessionsTick(Instant),
}

mod iced {
    use super::{Duration, Instant, Message, Timer};
    pub struct Subscription(pub Duration);
    pub mod time {
        use super::{Duration, Subscription};
        pub fn every(duration: Duration) -> Subscription { Subscription(duration) }
    }
    impl Subscription {
        pub fn map(self, message: impl Fn(Instant) -> Message) -> (Timer, Duration) {
            let timer = match message(Instant::now()) {
                Message::TaskTick(_) => Timer::Tasks,
                Message::AgentSessionsTick(_) => Timer::Catalog,
            };
            (timer, self.0)
        }
    }
}

struct Config { experimental_task_sidebar: bool }
#[derive(Default)]
struct Runtime { activity: bool, fast: bool, hosted: bool }
impl Runtime {
    fn has_any_activity(&self) -> bool { self.activity }
    fn needs_fast_poll(&self) -> bool { self.fast }
    fn needs_host_poll(&self) -> bool { self.hosted }
}

struct Diff { is_open: bool, loading: bool }
impl Diff { fn state(&self) -> &Self { self } }

struct Panel { pending_creation: Option<()>, diff: Diff, prompt_poll: bool }
impl Panel { fn prompt_poll_active(&self) -> bool { self.prompt_poll } }

struct App {
    workspace_wake: Option<WorkspaceWake>,
    focused: bool,
    config: Config,
    tasks_visible: bool,
    agent_runtime: Runtime,
    task_panel: Panel,
    catalog_busy: bool,
    catalog_visible: bool,
    desktop_bindings: bool,
    agent_sessions_polled_at: Option<Instant>,
    task_ticks: usize,
    catalog_ticks: usize,
}

impl App {
    fn tasks_surface_visible(&self) -> bool { self.tasks_visible }
    fn agent_sessions_background_work(&self) -> bool { self.catalog_busy }
    fn agent_sessions_idle_poll_needed(&self) -> bool { self.catalog_visible }
    fn has_desktop_agent_sessions(&self) -> bool { self.desktop_bindings }
    fn subscriptions(&self) -> Vec<(Timer, Duration)> {
        let mut subs = Vec::new();
        SUBSCRIPTIONS
        subs
    }
    fn tasks_tick(&mut self) { self.task_ticks += 1; }
    fn poll_agent_sessions(&mut self, scheduled_at: Instant) {
        self.agent_sessions_polled_at = Some(scheduled_at);
        self.catalog_ticks += 1;
    }
    fn update(&mut self, message: Message) {
        match message {
            TASK_TICK_ARM
            Message::AgentSessionsTick(scheduled_at) => self.poll_agent_sessions(scheduled_at),
        }
    }
}

POLL_DEADLINE

fn app() -> App {
    App {
        workspace_wake: None,
        focused: true,
        config: Config { experimental_task_sidebar: true },
        tasks_visible: false,
        agent_runtime: Runtime::default(),
        task_panel: Panel { pending_creation: None, diff: Diff { is_open: true, loading: false }, prompt_poll: false },
        catalog_busy: false,
        catalog_visible: false,
        desktop_bindings: false,
        agent_sessions_polled_at: None,
        task_ticks: 0,
        catalog_ticks: 0,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn workspace_wake_does_not_add_or_replace_periodic_work() {
    let mut a = app();
    a.workspace_wake = Some(WorkspaceWake);
    assert_eq!(a.subscriptions(), vec![(Timer::Wake, Duration::ZERO)]);
    a.agent_runtime.hosted = true;
    a.catalog_busy = true;
    let mut subscriptions = a.subscriptions();
    let count = subscriptions.len();
    subscriptions.retain(|(timer, _)| *timer != Timer::Wake);
    assert_eq!(count, subscriptions.len() + 1);
    a.workspace_wake = None;
    assert_eq!(subscriptions, a.subscriptions());
}

#[test]
fn completed_diff_does_not_poll_hidden_panel() {
    let a = app();
    assert!(a.task_panel.diff.is_open);
    assert!(a.subscriptions().is_empty());
}

#[test]
fn task_admission_and_worker_cadences() {
    for flags in 0..512 {
        let mut a = app();
        a.focused = flags & 1 != 0;
        a.tasks_visible = flags & 2 != 0;
        a.config.experimental_task_sidebar = flags & 4 != 0;
        a.agent_runtime.activity = flags & 8 != 0;
        a.agent_runtime.fast = a.agent_runtime.activity && flags & 16 != 0;
        a.agent_runtime.hosted = flags & 32 != 0;
        a.task_panel.pending_creation = (flags & 64 != 0).then_some(());
        a.task_panel.diff.loading = flags & 128 != 0;
        a.task_panel.prompt_poll = flags & 256 != 0;
        let foreground = a.focused && a.tasks_visible && a.config.experimental_task_sidebar;
        let admitted = foreground || a.agent_runtime.activity || a.agent_runtime.hosted
            || a.task_panel.pending_creation.is_some() || a.task_panel.diff.loading;
        let fast = a.agent_runtime.fast || a.task_panel.prompt_poll
            || a.task_panel.pending_creation.is_some() || a.task_panel.diff.loading;
        let expected = if admitted {
            vec![(Timer::Tasks, Duration::from_millis(if fast { 50 } else { 500 }))]
        } else {
            vec![]
        };
        assert_eq!(a.subscriptions(), expected, "flags={flags}");
    }
}

#[test]
fn idle_catalog_reuses_hosted_timer() {
    let mut a = app();
    a.catalog_visible = true;
    a.agent_runtime.hosted = true;
    assert_eq!(a.subscriptions(), vec![(Timer::Tasks, Duration::from_millis(500))]);
    a.agent_runtime.hosted = false;
    assert_eq!(a.subscriptions(), vec![(Timer::Catalog, Duration::from_secs(1))]);
    a.desktop_bindings = true;
    assert!(a.subscriptions().is_empty(), "existing desktop timer covers the catalog");
}

#[test]
fn hidden_catalog_worker_retains_fast_timer() {
    let mut a = app();
    a.focused = false;
    a.catalog_busy = true;
    assert_eq!(a.subscriptions(), vec![(Timer::Catalog, Duration::from_millis(100))]);
    a.agent_runtime.hosted = true;
    assert_eq!(a.subscriptions(), vec![
        (Timer::Tasks, Duration::from_millis(500)),
        (Timer::Catalog, Duration::from_millis(100)),
    ]);
    a.catalog_busy = false;
    assert_eq!(a.subscriptions(), vec![(Timer::Tasks, Duration::from_millis(500))]);
}

#[test]
fn scheduled_wakes_preserve_catalog_cadence_without_draining_busy_workers() {
    let mut a = app();
    a.catalog_visible = true;
    let start = Instant::now();
    for index in 0..8 {
        a.update(Message::TaskTick(start + Duration::from_millis(index * 500)));
        assert_eq!(a.catalog_ticks, index as usize / 2 + 1);
    }
    a.catalog_busy = true;
    a.update(Message::TaskTick(start + Duration::from_secs(5)));
    assert_eq!(a.catalog_ticks, 4);
    a.update(Message::AgentSessionsTick(start + Duration::from_secs(5)));
    assert_eq!(a.catalog_ticks, 5);
    assert_eq!(a.task_ticks, 9);
    a.catalog_busy = false;
    a.desktop_bindings = true;
    a.update(Message::TaskTick(start + Duration::from_secs(7)));
    assert_eq!(a.catalog_ticks, 5);
    assert_eq!(a.task_ticks, 10);
}
'''


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check-regression', action='store_true')
    args = parser.parse_args()
    source = (ROOT / 'src/main.rs').read_text()
    task_and_catalog = '        let tasks_open =' + source.split('        let tasks_open =', 1)[1]
    task_and_catalog = task_and_catalog.split('        // The blink tick', 1)[0]
    task_tick = '            Message::TaskTick(scheduled_at) =>' + source.split(
        '            Message::TaskTick(scheduled_at) =>', 1)[1].split('            Message::', 1)[0]
    deadline = 'const AGENT_SESSIONS_IDLE_INTERVAL:' + source.split(
        'const AGENT_SESSIONS_IDLE_INTERVAL:', 1)[1].split('/// A labeled settings row:', 1)[0]
    fixture = FIXTURE.replace('TASK_TICK_ARM', task_tick).replace('POLL_DEADLINE', deadline)
    variants = [('current', task_and_catalog, None)]
    if args.check_regression:
        duplicate_tick = task_and_catalog.replace(
            'else if !task_polling\n            && !self.has_desktop_agent_sessions()',
            'else if !self.has_desktop_agent_sessions()',
        )
        hidden_diff = task_and_catalog.replace(
            '|| self.task_panel.diff.state().loading',
            '|| self.task_panel.diff.is_open || self.task_panel.diff.state().loading', 1,
        )
        assert duplicate_tick != task_and_catalog and hidden_diff != task_and_catalog
        variants.extend([
            ('duplicate-catalog-tick', duplicate_tick, 'idle_catalog_reuses_hosted_timer'),
            ('hidden-completed-diff', hidden_diff, 'completed_diff_does_not_poll_hidden_panel'),
        ])
    with tempfile.TemporaryDirectory(prefix='frost-task-polling-') as directory:
        temp = Path(directory)
        for name, branch, expected_failure in variants:
            path = temp / f'{name}.rs'
            path.write_text(fixture.replace('SUBSCRIPTIONS', branch))
            binary = temp / name
            subprocess.run([os.environ.get('RUSTC', 'rustc'), '--edition=2021', '--test',
                            str(path), '-o', str(binary)], check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True)
            print(f'{name}\n{result.stdout}')
            if expected_failure is None:
                assert result.returncode == 0, result.stderr
            else:
                assert result.returncode != 0
                assert f'{expected_failure} ... FAILED' in result.stdout
    print('Task and catalog polling checks passed.')


if __name__ == '__main__':
    run()
