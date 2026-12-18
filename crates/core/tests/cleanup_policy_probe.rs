// Independent verifier probe (S3/S6/S7): derived from the spec, not from the writer's tests.
use std::path::{Path, PathBuf};

use eco_core::{
    AudioEntry, AudioRetention, CleanupMode, CleanupPlan, LocalDate, cleanup_plan, format_size,
};

fn d(year: i32, month: u32, day: u32) -> LocalDate {
    LocalDate { year, month, day }
}

fn e(id: i64, when: LocalDate, text: &str) -> AudioEntry {
    AudioEntry {
        id,
        date: when,
        has_text: !text.trim().is_empty(),
        path: PathBuf::from(format!("/rec/{id}.wav")),
    }
}

fn ids(plan: &CleanupPlan) -> Vec<i64> {
    let mut v: Vec<i64> = plan.audios.iter().map(|a| a.id).collect();
    v.sort();
    v
}

fn today() -> LocalDate {
    d(2026, 12, 13)
}

// S3: on the 13th with "1 día", the 12th is deleted and the 13th is kept.
#[test]
fn s3_one_day_deletes_the_12th_and_keeps_the_13th() {
    let entries = vec![
        e(1, d(2026, 12, 11), "texto"),
        e(2, d(2026, 12, 12), "texto"),
        e(3, d(2026, 12, 13), "texto"),
    ];
    let plan = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Automatic,
        AudioRetention::OneDay,
        None,
    );
    assert_eq!(ids(&plan), vec![1, 2]);
}

// S3: N days deletes dates on or before today-N and keeps the day after.
#[test]
fn s3_seven_and_thirty_day_boundaries() {
    let entries = vec![
        e(1, d(2026, 12, 5), "texto"),
        e(2, d(2026, 12, 6), "texto"), // today - 7
        e(3, d(2026, 12, 7), "texto"), // today - 6
    ];
    let seven = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Automatic,
        AudioRetention::SevenDays,
        None,
    );
    assert_eq!(ids(&seven), vec![1, 2]);

    let entries = vec![
        e(1, d(2026, 11, 12), "texto"),
        e(2, d(2026, 11, 13), "texto"), // today - 30
        e(3, d(2026, 11, 14), "texto"), // today - 29
    ];
    let thirty = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Automatic,
        AudioRetention::ThirtyDays,
        None,
    );
    assert_eq!(ids(&thirty), vec![1, 2]);
}

// S4/S3: "Nunca" disables automatic cleanup entirely, even for ancient audio.
#[test]
fn s3_never_deletes_nothing_automatically() {
    let entries = vec![e(1, d(1999, 1, 1), "texto"), e(2, d(2026, 12, 12), "texto")];
    let none = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Automatic,
        AudioRetention::Never,
        None,
    );
    assert_eq!(ids(&none), Vec::<i64>::new());
    // S6: the manual button still deletes both, regardless of age and setting.
    let manual = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Manual,
        AudioRetention::Never,
        None,
    );
    assert_eq!(ids(&manual), vec![1, 2]);
}

// S3: year and leap-day boundaries.
#[test]
fn s3_year_and_leap_day_boundaries() {
    let entries = vec![e(1, d(2025, 12, 31), "texto"), e(2, d(2026, 1, 1), "texto")];
    let plan = cleanup_plan(
        &entries,
        d(2026, 1, 1),
        CleanupMode::Automatic,
        AudioRetention::OneDay,
        None,
    );
    assert_eq!(ids(&plan), vec![1]);

    let entries = vec![e(1, d(2028, 2, 29), "texto"), e(2, d(2028, 3, 1), "texto")];
    let plan = cleanup_plan(
        &entries,
        d(2028, 3, 1),
        CleanupMode::Automatic,
        AudioRetention::OneDay,
        None,
    );
    assert_eq!(ids(&plan), vec![1]);
}

// S3: the civil-day math matches Unix day numbers (independent oracle: date(1)).
#[test]
fn s3_day_numbers_match_unix_epoch() {
    assert_eq!(d(1970, 1, 1).days_before(d(1970, 1, 1)), 0);
    assert_eq!(d(1969, 12, 31).days_before(d(1970, 1, 1)), 1);
    assert_eq!(d(1970, 1, 1).days_before(d(2000, 1, 1)), 10957);
    assert_eq!(d(1970, 1, 1).days_before(d(2026, 12, 13)), 20800);
    assert_eq!(d(2028, 2, 29).days_before(d(2028, 3, 1)), 1);
    assert_eq!(d(2000, 3, 1).days_before(d(2000, 2, 29)), -1);
}

// S7: empty or whitespace-only text is never deleted, in either mode.
#[test]
fn s7_entries_without_text_are_never_planned() {
    let entries = vec![
        e(1, d(2020, 1, 1), ""),
        e(2, d(2020, 1, 1), "   "),
        e(3, d(2020, 1, 1), "\t\n "),
        e(4, d(2020, 1, 1), "texto"),
    ];
    let auto = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Automatic,
        AudioRetention::OneDay,
        None,
    );
    assert_eq!(ids(&auto), vec![4]);
    let manual = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Manual,
        AudioRetention::OneDay,
        None,
    );
    assert_eq!(ids(&manual), vec![4]);
}

// S7: the file being recorded/transcribed is never planned, even if an old
// entry with text references the same path.
#[test]
fn s7_the_in_progress_path_is_never_planned() {
    let entries = vec![
        e(1, d(2026, 12, 12), "viejo"),
        e(2, d(2026, 12, 12), "en curso"),
    ];
    let busy: PathBuf = entries[1].path.clone();
    let auto = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Automatic,
        AudioRetention::OneDay,
        Some(busy.as_path()),
    );
    assert_eq!(ids(&auto), vec![1]);
    let manual = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Manual,
        AudioRetention::OneDay,
        Some(busy.as_path()),
    );
    assert_eq!(ids(&manual), vec![1]);
    // A different in-progress path does not hide deletable entries.
    let other = Path::new("/rec/otro.wav");
    let manual = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Manual,
        AudioRetention::OneDay,
        Some(other),
    );
    assert_eq!(ids(&manual), vec![1, 2]);
}

// S7: the plan contains exactly the eligible history paths, nothing discovered
// on its own (the policy never scans recordings/).
#[test]
fn s7_plan_paths_come_only_from_history() {
    let entries = vec![
        e(1, d(2026, 12, 12), "texto"),
        e(2, d(2026, 12, 13), "texto"),
    ];
    let plan = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Manual,
        AudioRetention::OneDay,
        None,
    );
    let mut planned: Vec<PathBuf> = plan.audios.iter().map(|a| a.path.clone()).collect();
    planned.sort();
    let mut expected: Vec<PathBuf> = entries.iter().map(|x| x.path.clone()).collect();
    expected.sort();
    assert_eq!(planned, expected);
}

// S6: manual ignores age; the shown size uses the same policy.
#[test]
fn s6_manual_deletes_today_and_old_and_size_is_spanish() {
    let entries = vec![e(1, d(2026, 12, 13), "hoy"), e(2, d(2020, 1, 1), "viejo")];
    let plan = cleanup_plan(
        &entries,
        today(),
        CleanupMode::Manual,
        AudioRetention::OneDay,
        None,
    );
    assert_eq!(ids(&plan), vec![1, 2]);
    assert_eq!(format_size(381_000_000), "381 MB");
    assert_eq!(format_size(0), "0 B");
    assert_eq!(format_size(812_400), "812 KB");
    assert_eq!(format_size(1_600_000_000), "1,6 GB");
}
