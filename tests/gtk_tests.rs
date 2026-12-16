//! GTK integration tests: the only tests that need a live GTK
//! display. gtk-rs panics if GTK is initialised from two different
//! threads, and the test harness runs each test on its own thread
//! even with `--test-threads=1`, so these live in ONE test function
//! running its subtests sequentially on that thread. Without a
//! display it prints a visible SKIP line instead of passing
//! silently.

use pcmanfm_rs::dnd::{drop_targets, uri_targets, URI_INFO, URI_TARGET, XDS_INFO, XDS_TARGET};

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
    uri_targets_check();
    pcmanfm_rs::ui::gtk_dual_pane_test();
}
