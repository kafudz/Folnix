//! GTK integration tests: the only tests that need a live GTK
//! display. gtk-rs panics if GTK is initialised from two different
//! threads, and the test harness runs each test on its own thread
//! even with `--test-threads=1`. So there is ONE test function
//! running its subtests sequentially on that thread; each subtest
//! is wrapped in catch_unwind so one failure doesn't hide the
//! rest. Without a display it prints a visible SKIP line instead
//! of passing silently.
use gtk::prelude::*;

use std::panic;

use folnix::dnd::{drop_targets, uri_targets, URI_INFO, URI_TARGET, XDS_INFO, XDS_TARGET};

fn run_subtest(name: &str, f: impl FnOnce()) -> Result<(), String> {
    match panic::catch_unwind(panic::AssertUnwindSafe(f)) {
        Ok(()) => Ok(()),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            println!("SUBTEST FAILED {name}: {msg}");
            Err(msg)
        }
    }
}

fn uri_targets_check() {
    // Regression: SAME_APP|OTHER_APP together are conjunctive in
    // gtk_drag_dest_find_target(), making the target unmatchable and
    // silently breaking every drag. The URI target must carry no
    // such restriction.
    for entry in uri_targets() {
        assert_eq!(entry.target(), URI_TARGET);
        assert_eq!(entry.flags(), gtk::TargetFlags::empty());
        assert_eq!(entry.info(), URI_INFO);
    }
    let targets = drop_targets();
    assert_eq!(targets[0].target(), URI_TARGET);
    assert_eq!(targets[0].flags(), gtk::TargetFlags::empty());
    assert_eq!(targets[0].info(), URI_INFO);
    assert_eq!(targets[1].target(), XDS_TARGET);
    assert_eq!(targets[1].flags(), gtk::TargetFlags::OTHER_APP);
    assert_eq!(targets[1].info(), XDS_INFO);
}

#[test]
fn gtk_integration_suite() {
    if gtk::init().is_err() {
        println!("SKIP: gtk_tests requires a display (run under xvfb-run)");
        return;
    }
    let mut failures: Vec<String> = Vec::new();
    if let Err(msg) = run_subtest("uri_targets", uri_targets_check) {
        failures.push(format!("uri_targets: {msg}"));
    }
    if let Err(msg) = run_subtest("dual_pane", dual_pane_test) {
        failures.push(format!("dual_pane: {msg}"));
    }
    if let Err(msg) = run_subtest("folder_tree", folder_tree_test) {
        failures.push(format!("folder_tree: {msg}"));
    }
    if let Err(msg) = run_subtest("virtual_places", virtual_places_test) {
        failures.push(format!("virtual_places: {msg}"));
    }
    if let Err(msg) = run_subtest("list_reload", list_reload_test) {
        failures.push(format!("list_reload: {msg}"));
    }
    assert!(
        failures.is_empty(),
        "subtest failures:\n{}",
        failures.join("\n")
    );
}

/// Drive a real MainWindow through the dual-pane lifecycle.
/// Lives in the test binary (no test-only code in the library);
/// state is built via the hidden `for_tests` constructors with an
/// explicit scratch config dir, so no env vars are mutated.
/// Temporarily point $HOME at a scratch dir for one subtest,
/// restoring the previous value on drop (including panic unwind
/// via run_subtest's catch_unwind). The suite runs subtests
/// serially on one thread, so this cannot race another test.
struct HomeGuard(Option<std::ffi::OsString>);

impl HomeGuard {
    fn set(home: &std::path::Path) -> Self {
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", home);
        Self(previous)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
    }
}

fn folder_tree_test() {
    // Expand the Home root and confirm lazy children appear.
    // Reuse the (already registered) application from the dual-pane
    // subtest: a second register() on this thread panics in gio.
    let app: gtk::Application = gio::Application::default()
        .expect("application from dual_pane subtest")
        .downcast::<gtk::Application>()
        .expect("registered app is a GtkApplication");
    let root = std::env::temp_dir().join(format!("folnix-tree-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::create_dir_all(root.join("home/SubDir")).unwrap();
    std::fs::write(root.join("home/file.txt"), b"x").unwrap();
    // Point $HOME at the scratch home (instead of writing a probe
    // into the real home, whose contents a clean container runner
    // may lack entirely): the tree's Home root then has known
    // visible children, and nothing outside the temp dir is touched.
    let _home_guard = HomeGuard::set(&root.join("home"));
    let state = folnix::ui::AppState::for_tests(app.clone(), root.join("config"));
    let window = folnix::ui::MainWindow::for_tests(state.clone());
    window.test_register(&state);
    window.test_expand_tree_first_row();
    let children = window.test_tree_children();
    assert!(
        children.iter().any(|n| n == "SubDir") && children.iter().any(|n| n == "file.txt"),
        "lazy children loaded: {children:?}"
    );
    assert!(
        children.iter().all(|n| !n.starts_with('.')),
        "hidden skipped: {children:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn virtual_places_test() {
    // Trash view mirrors the real trash listing.
    let ctx = folnix::trash::TrashContext::default();
    let listed = ctx.list().unwrap_or_default().len();
    let view = folnix::ui::trash_view_entries_for_tests();
    assert_eq!(view.len(), listed);
}

fn dual_pane_test() {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "folnix-dual-pane-test-{}-{stamp}",
        std::process::id()
    ));
    let work = root.join("work");
    let subdir = work.join("subdir");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(work.join("alpha.txt"), b"a").unwrap();
    std::fs::write(work.join("gamma.txt"), b"g").unwrap();
    std::fs::write(subdir.join("beta.txt"), b"b").unwrap();
    let app_id = format!("org.github.kafudz.Folnix.DualTest{}", std::process::id());
    let app = gtk::Application::builder()
        .application_id(&app_id)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    // Emit startup so adding windows is not a GTK critical.
    let _ = app.register(gio::Cancellable::NONE);
    let state = folnix::ui::AppState::for_tests(app, root.join("config"));
    let window = folnix::ui::MainWindow::for_tests(state.clone());
    window.test_register(&state);

    // Pump the main context (scans and transfer completions
    // are delivered through it) until `cond` holds.
    let pump_until = |what: &str, cond: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if cond() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for async UI work: {what}"
            );
            // Dispatch a bounded burst, re-checking the condition and
            // deadline between iterations: recurring sources (e.g.
            // the 200ms folder watcher) can keep the context pending
            // indefinitely, and an unbounded drain loop would never
            // re-check either one.
            let context = glib::MainContext::default();
            for _ in 0..200 {
                if cond() {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for async UI work: {what}"
                );
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let page_path = |page: &folnix::ui::BrowserPage| page.test_path();
    let select_named = |page: &folnix::ui::BrowserPage, name: &str| {
        // Entries are set before the GTK models are populated (the
        // populate step runs as idle batches), so wait for the rows
        // to exist before selecting by index.
        pump_until("entry visible and models populated", &|| {
            let (icon_rows, list_rows) = page.test_model_lens();
            let populated = icon_rows.max(list_rows) as usize;
            page.test_entry_index(name).is_some() && populated >= page.test_entry_count()
        });
        let index = page.test_entry_index(name).unwrap();
        page.test_select(index);
        pump_until("selection applied", &|| {
            page.test_selected_paths().len() == 1
                && page.test_selected_paths()[0]
                    .file_name()
                    .is_some_and(|n| n == name)
        });
    };

    // Single pane to start.
    window.open_path(&work, false);
    assert_eq!(window.test_pane_len(false), 1);
    assert_eq!(window.test_pane_len(true), 0);
    assert!(!window.test_dual());
    assert_eq!(window.all_pages().len(), 1);
    // "Show Side Pane" (F9) flips the sidebar visibility.
    assert!(window.test_sidebar_box().is_visible());
    window.test_toggle_side_pane();
    assert!(!window.test_sidebar_box().is_visible());
    window.test_toggle_side_pane();
    assert!(window.test_sidebar_box().is_visible());
    // The search bar lives at the top of the side pane
    // (the toolbar is in the main pane's top row).
    assert_eq!(
        window.test_search_entry().parent(),
        Some(window.test_sidebar_box().clone().upcast::<gtk::Widget>())
    );

    // Open subdir in the second pane.
    window.open_in_new_pane(&subdir, false);
    assert!(window.test_dual());
    assert_eq!(window.test_pane_len(false), 1);
    assert_eq!(window.test_pane_len(true), 1);
    assert_eq!(window.all_pages().len(), 2);
    assert_eq!(
        page_path(&window.test_pane_page(true, 0).expect("pane2 page")),
        subdir
    );
    let active = window.active_page().expect("active page in new pane");
    assert_eq!(page_path(&active), subdir);

    // Toggle hides without discarding tabs, then shows again.
    window.toggle_second_pane();
    assert!(!window.test_dual());
    assert_eq!(window.test_pane_len(true), 1);
    // The Preferences checkbox path: setting the state it
    // already is in is a no-op; setting the other toggles.
    window.set_dual_pane(false);
    assert!(!window.test_dual());
    window.set_dual_pane(true);
    assert!(window.test_dual());
    assert_eq!(window.test_pane_len(true), 1);

    // Copy alpha.txt from pane 1 into pane 2's folder.
    let source = window.test_pane_page(false, 0).expect("pane1 page").clone();
    select_named(&source, "alpha.txt");
    // The scan updated the disk slider for this folder's device.
    assert!((0.0..=1.0).contains(&window.test_disk_bar().value()));
    assert!(window.test_disk_bar().tooltip_text().is_some());

    window.copy_move_to_other_pane(source.clone(), false);
    pump_until("alpha copied", &|| subdir.join("alpha.txt").exists());
    assert!(work.join("alpha.txt").exists(), "copy keeps the source");

    // Move gamma.txt across; the source must be gone.
    select_named(&source, "gamma.txt");
    window.copy_move_to_other_pane(source.clone(), true);
    pump_until("gamma moved", &|| {
        subdir.join("gamma.txt").exists() && !work.join("gamma.txt").exists()
    });

    // Closing the last main-pane tab promotes pane 2's tab
    // instead of leaving a blank main pane.
    let first_page = source.clone();
    window.close_page(&first_page);
    assert!(!window.test_dual());
    assert_eq!(window.test_pane_len(false), 1);
    assert_eq!(window.test_pane_len(true), 0);
    assert_eq!(
        page_path(&window.test_pane_page(false, 0).expect("pane1 page")),
        subdir
    );
    assert_eq!(
        page_path(&window.active_page().expect("promoted page active")),
        subdir
    );

    // Reopen the second pane (seeded from the active folder),
    // then close it wholesale.
    window.toggle_second_pane();
    assert!(window.test_dual());
    assert_eq!(window.test_pane_len(true), 1);
    window.close_second_pane();
    assert!(!window.test_dual());
    assert_eq!(window.test_pane_len(true), 0);
    assert_eq!(window.test_pane_len(false), 1);

    let _ = std::fs::remove_dir_all(&root);
}

/// Regression: reloading a list view large enough to be refilled
/// off-screen asked GTK for the selection of a model-less tree view,
/// which panicked inside a callback and aborted the program.
fn list_reload_test() {
    use std::time::{Duration, Instant};
    let app: gtk::Application = gio::Application::default()
        .expect("application from dual_pane subtest")
        .downcast::<gtk::Application>()
        .expect("registered app is a GtkApplication");
    let root = std::env::temp_dir().join(format!("folnix-list-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    for index in 0..1500 {
        std::fs::write(work.join(format!("f{index:04}")), b"").unwrap();
    }
    // Earlier subtests delete folders their windows still watch; close
    // them, or their "cannot read" dialog would block this test.
    for leftover in app.windows() {
        leftover.close();
    }
    let _home_guard = HomeGuard::set(&root);
    let state = folnix::ui::AppState::for_tests(app, root.join("config"));
    let window = folnix::ui::MainWindow::for_tests(state.clone());
    window.test_register(&state);
    let pump = |cond: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        let context = glib::MainContext::default();
        while !cond() {
            assert!(Instant::now() < deadline, "timed out");
            context.iteration(false);
        }
    };
    window.open_path(&work, false);
    let page = window.test_pane_page(false, 0).expect("first page");
    pump(&|| page.test_model_lens().1 == 1500);
    for _ in 0..2 {
        page.test_reload_as_list();
        pump(&|| page.test_model_lens().1 == 0);
        pump(&|| page.test_model_lens().1 == 1500);
        page.test_select(3);
        assert_eq!(page.test_selected_paths().len(), 1);
    }
    // A closed tab must be freed, not kept alive by its own handlers.
    window.open_path(&work, true);
    let second = window.test_pane_page(false, 1).expect("second tab");
    pump(&|| second.test_model_lens().1 == 1500);
    let weak = second.test_weak_root();
    window.close_page(&second);
    drop(second);
    pump(&|| weak.upgrade().is_none());

    // The status bar slider drives the active page's icon size.
    let slider = window.test_zoom_slider();
    slider.set_value(3.0);
    assert_eq!(page.test_zoom(), 3);
    slider.set_value(0.0);
    assert_eq!(page.test_zoom(), 0);

    // Toolbar: the side pane toggle tracks the pane both ways.
    let toggle = window.test_side_pane_button();
    assert!(toggle.is_active() && window.test_sidebar_box().is_visible());
    toggle.clicked();
    assert!(!window.test_sidebar_box().is_visible());
    window.test_toggle_side_pane();
    assert!(toggle.is_active() && window.test_sidebar_box().is_visible());
    // Toolbar: New Tab opens another tab on the current folder.
    window.test_new_tab_button().clicked();
    assert_eq!(window.test_pane_len(false), 2);
    let extra = window.test_pane_page(false, 1).expect("new tab");
    assert_eq!(extra.test_path(), work);
    window.close_page(&extra);

    // Toolbar: Home opens $HOME in the current tab.
    let away = root.join("away");
    std::fs::create_dir_all(&away).unwrap();
    window.open_path(&away, false);
    window.test_home_button().clicked();
    assert_eq!(window.test_pane_len(false), 1);
    let page = window.test_pane_page(false, 0).expect("page");
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    assert_eq!(page.test_path(), home);
    window.open_path(&work, false);

    // Toolbar: New Pane opens and hides the second pane.
    let panes = window.test_new_pane_button();
    assert!(!panes.is_active() && !window.test_dual());
    panes.clicked();
    assert!(panes.is_active() && window.test_dual());
    panes.clicked();
    assert!(!panes.is_active() && !window.test_dual());
    // Hiding keeps its tabs; drop them before the session checks.
    window.close_second_pane();

    // Tabs and the second pane round-trip through a session.
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    window.open_path(&other, true);
    window.open_in_new_pane(&work, false);
    window
        .test_pane_page(false, 0)
        .expect("first tab")
        .test_reload_as_list();
    let mut session = window.test_session();
    assert_eq!(session.tabs[0], [work.clone(), other.clone()]);
    assert_eq!(session.tabs[1], std::slice::from_ref(&work));
    assert!(session.dual);
    // A folder deleted since the last run is skipped, and the active
    // index follows the tab it pointed at.
    session.tabs[0] = vec![work.clone(), root.join("gone"), other.clone()];
    session.active[0] = 2;
    let restored = folnix::ui::MainWindow::for_tests(state.clone());
    restored.test_register(&state);
    assert!(restored.test_restore_session(&session));
    assert_eq!(restored.test_pane_len(false), 2);
    assert_eq!(restored.test_pane_len(true), 1);
    assert!(restored.test_dual());
    assert_eq!(restored.test_session().tabs[0], [work.clone(), other]);
    assert_eq!(restored.test_session().active[0], 1);
    let empty = folnix::Session::default();
    assert!(!restored.test_restore_session(&empty));
    let _ = std::fs::remove_dir_all(&root);
}
