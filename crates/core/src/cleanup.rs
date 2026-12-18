//! Audio cleanup policy: which recordings may be deleted (S3/S6/S7).
//!
//! The decision is pure data: history entries, today's local date, the retention
//! setting and the path of a recording still in progress. Nothing here touches
//! the filesystem, so every boundary can be tested without deleting anything.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::settings::AudioRetention;

/// A calendar date in the timezone where the dictation was recorded.
///
/// Only whole days matter for cleanup (S3), so the policy compares dates
/// instead of instants. The conversion uses the civil-calendar algorithm, which
/// keeps leap years and month lengths correct without pulling a date crate into
/// the UI-free core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl LocalDate {
    /// Days since 1970-01-01 (negative before it).
    ///
    /// Howard Hinnant's civil-calendar algorithm: exact for every year the
    /// application can see, including leap days, without an external crate.
    pub(crate) fn days_since_epoch(self) -> i64 {
        let year = if self.month <= 2 {
            i64::from(self.year) - 1
        } else {
            i64::from(self.year)
        };
        let era = if year >= 0 { year } else { year - 399 } / 400;
        let year_of_era = year - era * 400;
        let month = i64::from(self.month);
        let day = i64::from(self.day);
        let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    /// Whole calendar days from `self` to `later`; negative when `later` is older.
    pub fn days_before(self, later: Self) -> i64 {
        later.days_since_epoch() - self.days_since_epoch()
    }
}

/// One history entry as the cleanup policy sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEntry {
    /// History id, for logging and for tests.
    pub id: i64,
    /// Local date on which the dictation was recorded (S3).
    pub date: LocalDate,
    /// Whether the entry has text; recordings without text are kept (S7).
    pub has_text: bool,
    /// WAV path stored in the history entry.
    pub path: PathBuf,
}

/// Why a cleanup was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupMode {
    /// At startup and after each dictation, following the retention setting (S3/S5).
    Automatic,
    /// «Borrar audios ahora»: every deletable audio, regardless of age (S6).
    Manual,
}

/// An audio the plan allows deleting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletableAudio {
    pub id: i64,
    pub path: PathBuf,
}

/// The audio files a cleanup may delete, in history order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupPlan {
    pub audios: Vec<DeletableAudio>,
}

impl CleanupPlan {
    pub fn is_empty(&self) -> bool {
        self.audios.is_empty()
    }

    pub fn len(&self) -> usize {
        self.audios.len()
    }
}

/// Decides which audio files may be deleted.
///
/// S7 applies to both modes: entries without text and the recording or
/// transcription in progress are never planned. Only paths referenced by the
/// given history entries are considered, so other files in `recordings/` are
/// never touched.
pub fn cleanup_plan(
    entries: &[AudioEntry],
    today: LocalDate,
    mode: CleanupMode,
    retention: AudioRetention,
    in_progress: Option<&Path>,
) -> CleanupPlan {
    // Automatic cleanup only plans recordings on or before today minus the
    // retention; the manual button plans every eligible recording (S3/S6).
    let cutoff = match mode {
        CleanupMode::Automatic => match retention.days() {
            Some(days) => Some(today.days_since_epoch() - i64::from(days)),
            // «Nunca» disables automatic cleanup entirely (S4).
            None => return CleanupPlan::default(),
        },
        CleanupMode::Manual => None,
    };
    // A path shared by several history rows is planned only when every row is
    // eligible, and only once (S7): one recent or text-less row protects the
    // file, and duplicates never schedule the same file twice.
    let mut seen = HashSet::new();
    let mut audios = Vec::new();
    for entry in entries {
        if !seen.insert(entry.path.clone()) {
            continue;
        }
        let all_rows_eligible =
            entries
                .iter()
                .filter(|other| other.path == entry.path)
                .all(|other| {
                    other.has_text
                        && !in_progress.is_some_and(|path| other.path.as_path() == path)
                        && cutoff.is_none_or(|cutoff| other.date.days_since_epoch() <= cutoff)
                });
        if all_rows_eligible {
            audios.push(DeletableAudio {
                id: entry.id,
                path: entry.path.clone(),
            });
        }
    }
    CleanupPlan { audios }
}

/// Human-readable size in Spanish, e.g. `381 MB`, `1,6 GB` or `812 KB`.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let value = bytes as f64;
    if bytes < 1_000 {
        format!("{bytes} B")
    } else if value < MB {
        format!("{:.0} KB", value / KB)
    } else if value < GB {
        format!("{:.0} MB", value / MB)
    } else {
        let gigabytes = value / GB;
        let text = if gigabytes.fract() == 0.0 {
            format!("{gigabytes:.0}")
        } else {
            format!("{gigabytes:.1}")
        };
        format!("{} GB", text.replace('.', ","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> LocalDate {
        LocalDate { year, month, day }
    }

    fn entry(id: i64, when: LocalDate, text: &str) -> AudioEntry {
        AudioEntry {
            id,
            date: when,
            has_text: !text.trim().is_empty(),
            path: PathBuf::from(format!("/tmp/eco/dictado-{id}.wav")),
        }
    }

    fn ids(plan: &CleanupPlan) -> Vec<i64> {
        plan.audios.iter().map(|audio| audio.id).collect()
    }

    fn today() -> LocalDate {
        date(2026, 12, 13)
    }

    #[test]
    fn one_day_deletes_yesterday_and_keeps_today() {
        let entries = vec![
            entry(1, date(2026, 12, 12), "ayer"),
            entry(2, date(2026, 12, 13), "hoy"),
        ];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            None,
        );
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn seven_days_deletes_on_the_boundary_and_keeps_the_day_after() {
        let entries = vec![
            entry(1, date(2026, 12, 6), "hace 7 días"),
            entry(2, date(2026, 12, 7), "hace 6 días"),
        ];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::SevenDays,
            None,
        );
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn thirty_days_deletes_on_the_boundary_and_keeps_the_day_after() {
        let entries = vec![
            entry(1, date(2026, 11, 13), "hace 30 días"),
            entry(2, date(2026, 11, 14), "hace 29 días"),
        ];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::ThirtyDays,
            None,
        );
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn never_deletes_nothing_automatically() {
        let entries = vec![
            entry(1, date(2020, 1, 1), "muy viejo"),
            entry(2, date(2026, 12, 12), "ayer"),
        ];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::Never,
            None,
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn manual_deletes_every_deletable_audio_regardless_of_age() {
        let entries = vec![
            entry(1, date(2026, 12, 13), "hoy"),
            entry(2, date(2020, 1, 1), "muy viejo"),
        ];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::Never,
            None,
        );
        assert_eq!(ids(&plan), vec![1, 2]);
    }

    #[test]
    fn recordings_without_text_are_never_deleted() {
        let entries = vec![
            entry(1, date(2026, 12, 12), ""),
            entry(2, date(2026, 12, 12), "   "),
            entry(3, date(2026, 12, 12), "texto"),
        ];
        let automatic = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            None,
        );
        let manual = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::Never,
            None,
        );
        assert_eq!(ids(&automatic), vec![3]);
        assert_eq!(ids(&manual), vec![3]);
    }

    #[test]
    fn the_recording_in_progress_is_never_deleted() {
        let entries = vec![
            entry(1, date(2026, 12, 12), "viejo"),
            entry(2, date(2026, 12, 13), "en curso"),
        ];
        let in_progress = entries[1].path.clone();
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::OneDay,
            Some(&in_progress),
        );
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn files_not_referenced_by_history_are_not_planned() {
        let entries = vec![entry(1, date(2026, 12, 12), "texto")];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::OneDay,
            None,
        );
        let stray = PathBuf::from("/tmp/eco/dictado-de-eco-record.wav");
        assert!(plan.audios.iter().all(|audio| audio.path != stray));
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn a_future_date_is_never_deleted() {
        let entries = vec![entry(1, date(2026, 12, 14), "mañana")];
        let plan = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            None,
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn day_differences_cross_months_years_and_leap_days() {
        assert_eq!(date(2026, 12, 12).days_before(today()), 1);
        assert_eq!(date(2025, 12, 31).days_before(date(2026, 1, 1)), 1);
        assert_eq!(date(2028, 2, 28).days_before(date(2028, 3, 1)), 2);
        assert_eq!(date(2027, 2, 28).days_before(date(2027, 3, 1)), 1);
        assert_eq!(date(2026, 12, 14).days_before(today()), -1);
    }

    fn entry_at(id: i64, when: LocalDate, text: &str, path: &str) -> AudioEntry {
        AudioEntry {
            id,
            date: when,
            has_text: !text.trim().is_empty(),
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn duplicate_eligible_paths_are_planned_once() {
        let path = "/tmp/eco/dictado-compartido.wav";
        let entries = vec![
            entry_at(1, date(2026, 12, 12), "uno", path),
            entry_at(2, date(2026, 12, 12), "dos", path),
        ];
        let automatic = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            None,
        );
        assert_eq!(automatic.len(), 1);
        assert_eq!(automatic.audios[0].id, 1);
        assert_eq!(automatic.audios[0].path, PathBuf::from(path));

        let manual = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::OneDay,
            None,
        );
        assert_eq!(manual.len(), 1);
    }

    #[test]
    fn a_too_recent_duplicate_blocks_automatic_cleanup_for_the_path() {
        let path = "/tmp/eco/dictado-compartido.wav";
        let entries = vec![
            entry_at(1, date(2026, 12, 12), "viejo", path),
            entry_at(2, date(2026, 12, 13), "hoy", path),
        ];
        let automatic = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            None,
        );
        assert!(automatic.is_empty());
        // Manual ignores age, so a shared path with text in both rows stays eligible once.
        let manual = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::OneDay,
            None,
        );
        assert_eq!(ids(&manual), vec![1]);
    }

    #[test]
    fn a_duplicate_without_text_blocks_the_shared_path() {
        let path = "/tmp/eco/dictado-compartido.wav";
        let entries = vec![
            entry_at(1, date(2026, 12, 12), "texto", path),
            entry_at(2, date(2026, 12, 12), "   ", path),
        ];
        let automatic = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            None,
        );
        let manual = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::OneDay,
            None,
        );
        assert!(automatic.is_empty());
        assert!(manual.is_empty());
    }

    #[test]
    fn a_duplicate_in_progress_blocks_the_shared_path() {
        let path = "/tmp/eco/dictado-compartido.wav";
        let entries = vec![
            entry_at(1, date(2026, 12, 12), "texto", path),
            entry_at(2, date(2026, 12, 12), "en curso", path),
        ];
        let in_progress = PathBuf::from(path);
        let automatic = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Automatic,
            AudioRetention::OneDay,
            Some(in_progress.as_path()),
        );
        let manual = cleanup_plan(
            &entries,
            today(),
            CleanupMode::Manual,
            AudioRetention::OneDay,
            Some(in_progress.as_path()),
        );
        assert!(automatic.is_empty());
        assert!(manual.is_empty());
    }

    #[test]
    fn sizes_are_human_readable_in_spanish() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1_000), "1 KB");
        assert_eq!(format_size(812_400), "812 KB");
        assert_eq!(format_size(381_000_000), "381 MB");
        assert_eq!(format_size(1_600_000_000), "1,6 GB");
    }
}
