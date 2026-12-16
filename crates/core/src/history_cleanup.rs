//! History cleanup policy: which entries and recordings may be deleted (S4/S5/S6).
//!
//! The decision is pure data: history entries, today's local date, the requested
//! cleanup and the audio path of the dictation in progress. Nothing here touches
//! the database or the filesystem, so every boundary can be tested without
//! deleting a row or a file.

use std::path::Path;

use crate::cleanup::{DeletableAudio, LocalDate};
use crate::settings::HistoryRetention;

/// One history entry as the cleanup policy sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// History id, for logging and for tests.
    pub id: i64,
    /// Local date on which the dictation was recorded, or `None` when the
    /// stored date could not be parsed (S6: never deleted by age).
    pub date: Option<LocalDate>,
    /// WAV path stored in the history entry.
    pub path: std::path::PathBuf,
}

/// Why a history cleanup was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryCleanup {
    /// At startup and after each dictation, following «Conservar historial» (S5).
    Automatic(HistoryRetention),
    /// Manual «1 día»/«7 días»/«30 días»: the calendar-day rule, ignoring the
    /// setting (S4). On the 13th, «1 día» deletes the 12th and earlier.
    OlderThanDays(u32),
    /// Manual «Todo»: every entry, including ones with unparsable dates (S4/S6).
    Everything,
}

impl HistoryCleanup {
    /// Whether the user asked for it (S6: a manual failure shows a notice).
    pub fn is_manual(self) -> bool {
        !matches!(self, Self::Automatic(_))
    }

    /// Entries on or before `cutoff` (days since the epoch), or `None` for «Todo».
    fn cutoff(self, today: LocalDate) -> Option<Option<i64>> {
        let days = match self {
            // «Nunca» disables automatic cleanup entirely (S5).
            Self::Automatic(retention) => retention.days()?,
            Self::OlderThanDays(days) => days,
            Self::Everything => return Some(None),
        };
        Some(Some(today.days_since_epoch() - i64::from(days)))
    }
}

/// The history rows a cleanup may delete, plus their audio files (S4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryCleanupPlan {
    /// Rows to delete, in history order.
    pub ids: Vec<i64>,
    /// Audio files to delete; a path referenced by any row that is kept stays
    /// (the same shared-path rule as the audio cleanup).
    pub audios: Vec<DeletableAudio>,
}

impl HistoryCleanupPlan {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }
}

/// Decides which history rows and recordings may be deleted.
///
/// S6 applies to both modes: the audio of the dictation in progress or being
/// transcribed protects every row that references it, and an unparsable date
/// is only deleted by «Todo». A shared audio path is planned only when every
/// row referencing it is planned, so a kept row never loses its recording.
pub fn history_cleanup_plan(
    entries: &[HistoryEntry],
    today: LocalDate,
    cleanup: HistoryCleanup,
    in_progress: Option<&Path>,
) -> HistoryCleanupPlan {
    let Some(cutoff) = cleanup.cutoff(today) else {
        return HistoryCleanupPlan::default();
    };
    let eligible = |entry: &HistoryEntry| {
        !in_progress.is_some_and(|path| entry.path.as_path() == path)
            && match cutoff {
                Some(cutoff) => entry
                    .date
                    .is_some_and(|date| date.days_since_epoch() <= cutoff),
                None => true,
            }
    };
    let mut plan = HistoryCleanupPlan::default();
    let mut seen = std::collections::HashSet::new();
    for entry in entries.iter().filter(|entry| eligible(entry)) {
        plan.ids.push(entry.id);
        if !seen.insert(entry.path.clone()) {
            continue;
        }
        let all_rows_planned = entries
            .iter()
            .filter(|other| other.path == entry.path)
            .all(eligible);
        if all_rows_planned {
            plan.audios.push(DeletableAudio {
                id: entry.id,
                path: entry.path.clone(),
            });
        }
    }
    plan
}

/// S10: how many entries each range of the «Borrar historial…» modal would
/// delete, so the confirm button can name the count before anything is
/// deleted. The driver fills it with the same plan the deletion itself uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryCleanupCounts {
    /// Entries «más de 1 día» would delete.
    pub older_than_1_day: usize,
    /// Entries «más de 7 días» would delete.
    pub older_than_7_days: usize,
    /// Entries «más de 30 días» would delete.
    pub older_than_30_days: usize,
    /// Entries «Todo» would delete, unparsable dates included (S6).
    pub everything: usize,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn date(year: i32, month: u32, day: u32) -> LocalDate {
        LocalDate { year, month, day }
    }

    fn today() -> LocalDate {
        date(2026, 12, 13)
    }

    fn entry(id: i64, when: Option<LocalDate>, path: &str) -> HistoryEntry {
        HistoryEntry {
            id,
            date: when,
            path: PathBuf::from(path),
        }
    }

    fn ids(plan: &HistoryCleanupPlan) -> Vec<i64> {
        plan.ids.clone()
    }

    fn audio_paths(plan: &HistoryCleanupPlan) -> Vec<PathBuf> {
        plan.audios.iter().map(|audio| audio.path.clone()).collect()
    }

    #[test]
    fn one_day_deletes_yesterday_and_keeps_today() {
        let entries = vec![
            entry(1, Some(date(2026, 12, 12)), "/rec/uno.wav"),
            entry(2, Some(date(2026, 12, 13)), "/rec/dos.wav"),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::OlderThanDays(1), None);
        assert_eq!(ids(&plan), vec![1]);
        assert_eq!(audio_paths(&plan), vec![PathBuf::from("/rec/uno.wav")]);
        assert_eq!(plan.audios[0].id, 1);
    }

    #[test]
    fn seven_days_deletes_on_the_boundary_and_keeps_the_day_after() {
        let entries = vec![
            entry(1, Some(date(2026, 12, 6)), "/rec/uno.wav"),
            entry(2, Some(date(2026, 12, 7)), "/rec/dos.wav"),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::OlderThanDays(7), None);
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn thirty_days_deletes_on_the_boundary_and_keeps_the_day_after() {
        let entries = vec![
            entry(1, Some(date(2026, 11, 13)), "/rec/uno.wav"),
            entry(2, Some(date(2026, 11, 14)), "/rec/dos.wav"),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::OlderThanDays(30), None);
        assert_eq!(ids(&plan), vec![1]);
    }

    #[test]
    fn automatic_cleanup_uses_the_configured_retention() {
        let entries = vec![
            entry(1, Some(date(2026, 12, 12)), "/rec/ayer.wav"),
            entry(2, Some(date(2026, 12, 1)), "/rec/viejo.wav"),
        ];
        let one = history_cleanup_plan(
            &entries,
            today(),
            HistoryCleanup::Automatic(HistoryRetention::OneDay),
            None,
        );
        assert_eq!(ids(&one), vec![1, 2]);
        let week = history_cleanup_plan(
            &entries,
            today(),
            HistoryCleanup::Automatic(HistoryRetention::SevenDays),
            None,
        );
        assert_eq!(ids(&week), vec![2]);
        let month = history_cleanup_plan(
            &entries,
            today(),
            HistoryCleanup::Automatic(HistoryRetention::ThirtyDays),
            None,
        );
        assert!(month.is_empty());
    }

    #[test]
    fn automatic_never_deletes_nothing() {
        let entries = vec![entry(1, Some(date(2020, 1, 1)), "/rec/viejo.wav")];
        let plan = history_cleanup_plan(
            &entries,
            today(),
            HistoryCleanup::Automatic(HistoryRetention::Never),
            None,
        );
        assert!(plan.is_empty());
        assert!(plan.audios.is_empty());
    }

    #[test]
    fn everything_deletes_every_entry() {
        let entries = vec![
            entry(1, Some(date(2026, 12, 13)), "/rec/hoy.wav"),
            entry(2, Some(date(2020, 1, 1)), "/rec/viejo.wav"),
            entry(3, None, "/rec/roto.wav"),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::Everything, None);
        assert_eq!(ids(&plan), vec![1, 2, 3]);
        assert_eq!(audio_paths(&plan).len(), 3);
    }

    #[test]
    fn unparsable_dates_are_never_deleted_by_age() {
        let entries = vec![
            entry(1, None, "/rec/roto.wav"),
            entry(2, Some(date(2020, 1, 1)), "/rec/viejo.wav"),
        ];
        for cleanup in [
            HistoryCleanup::OlderThanDays(1),
            HistoryCleanup::Automatic(HistoryRetention::ThirtyDays),
        ] {
            let plan = history_cleanup_plan(&entries, today(), cleanup, None);
            assert_eq!(ids(&plan), vec![2], "{cleanup:?}");
            assert_eq!(audio_paths(&plan), vec![PathBuf::from("/rec/viejo.wav")]);
        }
    }

    #[test]
    fn the_dictation_in_progress_is_never_deleted() {
        let entries = vec![
            entry(1, Some(date(2020, 1, 1)), "/rec/viejo.wav"),
            entry(2, Some(date(2020, 1, 1)), "/rec/en-curso.wav"),
        ];
        let in_progress = PathBuf::from("/rec/en-curso.wav");
        for cleanup in [
            HistoryCleanup::OlderThanDays(1),
            HistoryCleanup::Everything,
        ] {
            let plan = history_cleanup_plan(&entries, today(), cleanup, Some(in_progress.as_path()));
            assert_eq!(ids(&plan), vec![1], "{cleanup:?}");
            assert_eq!(audio_paths(&plan), vec![PathBuf::from("/rec/viejo.wav")]);
        }
    }

    #[test]
    fn a_future_date_is_only_deleted_by_everything() {
        let entries = vec![entry(1, Some(date(2026, 12, 14)), "/rec/manana.wav")];
        assert!(
            history_cleanup_plan(&entries, today(), HistoryCleanup::OlderThanDays(1), None)
                .is_empty()
        );
        let all = history_cleanup_plan(&entries, today(), HistoryCleanup::Everything, None);
        assert_eq!(ids(&all), vec![1]);
    }

    #[test]
    fn a_shared_audio_path_survives_while_a_kept_row_references_it() {
        let shared = "/rec/compartido.wav";
        let entries = vec![
            entry(1, Some(date(2026, 12, 12)), shared),
            entry(2, Some(date(2026, 12, 13)), shared),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::OlderThanDays(1), None);
        assert_eq!(ids(&plan), vec![1], "la fila vieja se borra");
        assert!(plan.audios.is_empty(), "la fila de hoy conserva el audio");

        let all = history_cleanup_plan(&entries, today(), HistoryCleanup::Everything, None);
        assert_eq!(ids(&all), vec![1, 2]);
        assert_eq!(audio_paths(&all), vec![PathBuf::from(shared)]);
    }

    #[test]
    fn duplicate_paths_of_deleted_rows_are_planned_once() {
        let shared = "/rec/compartido.wav";
        let entries = vec![
            entry(1, Some(date(2020, 1, 1)), shared),
            entry(2, Some(date(2020, 1, 2)), shared),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::Everything, None);
        assert_eq!(ids(&plan), vec![1, 2]);
        assert_eq!(audio_paths(&plan), vec![PathBuf::from(shared)]);
    }

    #[test]
    fn an_unparsable_duplicate_protects_the_shared_audio_from_age_based_cleanup() {
        let shared = "/rec/compartido.wav";
        let entries = vec![
            entry(1, Some(date(2020, 1, 1)), shared),
            entry(2, None, shared),
        ];
        let plan = history_cleanup_plan(&entries, today(), HistoryCleanup::OlderThanDays(1), None);
        assert_eq!(ids(&plan), vec![1]);
        assert!(plan.audios.is_empty());

        let all = history_cleanup_plan(&entries, today(), HistoryCleanup::Everything, None);
        assert_eq!(ids(&all), vec![1, 2]);
        assert_eq!(audio_paths(&all), vec![PathBuf::from(shared)]);
    }

    #[test]
    fn an_empty_history_has_an_empty_plan() {
        let plan = history_cleanup_plan(&[], today(), HistoryCleanup::Everything, None);
        assert!(plan.is_empty());
        assert!(plan.audios.is_empty());
    }

    #[test]
    fn manual_cleanups_are_flagged_as_manual() {
        assert!(HistoryCleanup::OlderThanDays(1).is_manual());
        assert!(HistoryCleanup::Everything.is_manual());
        assert!(!HistoryCleanup::Automatic(HistoryRetention::OneDay).is_manual());
        assert!(!HistoryCleanup::Automatic(HistoryRetention::Never).is_manual());
    }
}
