#![allow(clippy::expect_used)]
//! Independent verifier probes for S4/S5/S6 (history cleanup policy).

use std::path::PathBuf;

use eco_core::{
    HistoryCleanup, HistoryEntry, HistoryRetention, LocalDate, Settings, history_cleanup_plan,
};

fn d(year: i32, month: u32, day: u32) -> LocalDate {
    LocalDate { year, month, day }
}

fn e(id: i64, date: Option<LocalDate>, path: &str) -> HistoryEntry {
    HistoryEntry {
        id,
        date,
        path: PathBuf::from(path),
    }
}

fn ids(entries: &[HistoryEntry], today: LocalDate, cleanup: HistoryCleanup) -> Vec<i64> {
    history_cleanup_plan(entries, today, cleanup, None).ids
}

const TODAY: LocalDate = LocalDate {
    year: 2026,
    month: 12,
    day: 13,
};

#[test]
fn s4_one_day_on_the_13th_deletes_the_12th_and_keeps_the_13th() {
    let entries = [
        e(1, Some(d(2026, 12, 12)), "/r/a.wav"),
        e(2, Some(d(2026, 12, 13)), "/r/b.wav"),
        e(3, Some(d(2026, 12, 11)), "/r/c.wav"),
    ];
    assert_eq!(
        ids(&entries, TODAY, HistoryCleanup::OlderThanDays(1)),
        vec![1, 3]
    );
}

#[test]
fn s4_seven_and_thirty_days_follow_the_calendar_boundary() {
    let seven = [
        e(1, Some(d(2026, 12, 6)), "/r/a.wav"),
        e(2, Some(d(2026, 12, 7)), "/r/b.wav"),
    ];
    assert_eq!(
        ids(&seven, TODAY, HistoryCleanup::OlderThanDays(7)),
        vec![1]
    );
    let thirty = [
        e(1, Some(d(2026, 11, 13)), "/r/a.wav"),
        e(2, Some(d(2026, 11, 14)), "/r/b.wav"),
    ];
    assert_eq!(
        ids(&thirty, TODAY, HistoryCleanup::OlderThanDays(30)),
        vec![1]
    );
}

#[test]
fn s4_todo_deletes_every_entry_including_unparsable_dates() {
    let entries = [
        e(1, Some(d(2026, 12, 13)), "/r/hoy.wav"),
        e(2, Some(d(2019, 1, 1)), "/r/viejo.wav"),
        e(3, None, "/r/roto.wav"),
    ];
    let plan = history_cleanup_plan(&entries, TODAY, HistoryCleanup::Everything, None);
    assert_eq!(plan.ids, vec![1, 2, 3]);
    assert_eq!(plan.audios.len(), 3);
}

#[test]
fn s4_age_never_deletes_an_unparsable_date_and_keeps_its_audio() {
    let entries = [e(1, None, "/r/roto.wav")];
    for cleanup in [
        HistoryCleanup::OlderThanDays(1),
        HistoryCleanup::Automatic(HistoryRetention::OneDay),
    ] {
        let plan = history_cleanup_plan(&entries, TODAY, cleanup, None);
        assert!(plan.is_empty(), "{cleanup:?}");
        assert!(plan.audios.is_empty(), "{cleanup:?}");
    }
}

#[test]
fn s5_automatic_never_is_a_no_op_and_the_days_match_the_manual_rule() {
    let entries = [
        e(1, Some(d(2026, 12, 12)), "/r/ayer.wav"),
        e(2, Some(d(2026, 12, 1)), "/r/viejo.wav"),
        e(3, None, "/r/roto.wav"),
    ];
    let never = history_cleanup_plan(
        &entries,
        TODAY,
        HistoryCleanup::Automatic(HistoryRetention::Never),
        None,
    );
    assert!(never.is_empty());
    assert!(never.audios.is_empty());
    assert_eq!(
        ids(
            &entries,
            TODAY,
            HistoryCleanup::Automatic(HistoryRetention::OneDay)
        ),
        vec![1, 2]
    );
    assert_eq!(
        ids(
            &entries,
            TODAY,
            HistoryCleanup::Automatic(HistoryRetention::SevenDays)
        ),
        vec![2]
    );
    assert_eq!(
        ids(
            &entries,
            TODAY,
            HistoryCleanup::Automatic(HistoryRetention::ThirtyDays)
        ),
        Vec::<i64>::new()
    );
}

#[test]
fn s5_settings_default_to_never_and_an_old_file_gets_never() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    assert_eq!(
        Settings::default().history_retention,
        HistoryRetention::Never
    );
    std::fs::write(&path, "{\"auto_copy\": true}").expect("old settings");
    assert_eq!(
        Settings::load(&path).settings.history_retention,
        HistoryRetention::Never,
        "an old settings file keeps the default"
    );
    let settings = Settings {
        history_retention: HistoryRetention::ThirtyDays,
        ..Settings::default()
    };
    settings.save(&path).expect("save");
    assert_eq!(
        Settings::load(&path).settings.history_retention,
        HistoryRetention::ThirtyDays
    );
}

#[test]
fn s6_the_in_progress_audio_and_its_row_are_never_planned() {
    let entries = [
        e(1, Some(d(2020, 1, 1)), "/r/en-curso.wav"),
        e(2, Some(d(2020, 1, 1)), "/r/viejo.wav"),
    ];
    let in_progress = PathBuf::from("/r/en-curso.wav");
    for cleanup in [HistoryCleanup::OlderThanDays(1), HistoryCleanup::Everything] {
        let plan = history_cleanup_plan(&entries, TODAY, cleanup, Some(in_progress.as_path()));
        assert_eq!(plan.ids, vec![2], "{cleanup:?}");
        assert_eq!(plan.audios.len(), 1, "{cleanup:?}");
        assert_eq!(plan.audios[0].path, PathBuf::from("/r/viejo.wav"));
    }
}

#[test]
fn s4_a_shared_audio_is_kept_while_one_of_its_rows_survives() {
    let shared = "/r/compartido.wav";
    let entries = [
        e(1, Some(d(2026, 12, 12)), shared),
        e(2, Some(d(2026, 12, 13)), shared),
    ];
    let by_age = history_cleanup_plan(&entries, TODAY, HistoryCleanup::OlderThanDays(1), None);
    assert_eq!(by_age.ids, vec![1]);
    assert!(by_age.audios.is_empty(), "the kept row keeps its audio");
    let all = history_cleanup_plan(&entries, TODAY, HistoryCleanup::Everything, None);
    assert_eq!(all.ids, vec![1, 2]);
    assert_eq!(all.audios.len(), 1, "one deletion per file");
}

#[test]
fn s4_today_and_future_entries_survive_every_age_based_cleanup() {
    let entries = [
        e(1, Some(d(2026, 12, 13)), "/r/hoy.wav"),
        e(2, Some(d(2026, 12, 20)), "/r/futuro.wav"),
    ];
    for days in [1, 7, 30] {
        assert!(
            ids(&entries, TODAY, HistoryCleanup::OlderThanDays(days)).is_empty(),
            "{days}"
        );
    }
}

#[test]
fn s4_an_empty_history_plans_nothing() {
    let plan = history_cleanup_plan(&[], TODAY, HistoryCleanup::Everything, None);
    assert!(plan.is_empty());
    assert!(plan.audios.is_empty());
}
