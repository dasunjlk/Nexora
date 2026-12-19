//! A small personal task list.

use serde::{Deserialize, Serialize};

pub const MAX_TASK_LEN: usize = 200;
pub const MAX_TASKS: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub text: String,
    pub done: bool,
    pub created_unix: i64,
    #[serde(default)]
    pub done_unix: Option<i64>,
    /// Due day as days since Unix epoch (`datetime::days_from_civil`).
    #[serde(default)]
    pub due_day: Option<i64>,
    /// Start time as minutes since local midnight (0..1440).
    #[serde(default)]
    pub start_min: Option<u16>,
    /// End time as minutes since local midnight (0..1440).
    #[serde(default)]
    pub end_min: Option<u16>,
    /// Notify this many minutes before start (e.g. 10, 30, 60).
    #[serde(default)]
    pub notify_before_min: Option<u16>,
    /// True once the reminder has fired (or was suppressed for a completed/past task).
    #[serde(default)]
    pub notified: bool,
    /// Google Calendar event ID when synced.
    #[serde(default)]
    pub gcal_id: Option<String>,
    /// Remote RFC 3339 `updated` timestamp for conflict resolution.
    #[serde(default)]
    pub gcal_updated: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskList {
    pub tasks: Vec<Task>,
    pub next_id: u64,
}

impl Default for TaskList {
    fn default() -> Self {
        Self { tasks: Vec::new(), next_id: 1 }
    }
}

impl TaskList {
    /// Add a task; returns its id, or `None` for blank text / a full list.
    pub fn add(&mut self, text: &str, now_unix: i64) -> Option<u64> {
        self.add_scheduled(text, now_unix, None, None, None, None)
    }

    /// Add a task with optional due day, start/end minutes, and reminder offset.
    pub fn add_scheduled(
        &mut self,
        text: &str,
        now_unix: i64,
        due_day: Option<i64>,
        start_min: Option<u16>,
        end_min: Option<u16>,
        notify_before_min: Option<u16>,
    ) -> Option<u64> {
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || self.tasks.len() >= MAX_TASKS {
            return None;
        }
        let text: String = text.chars().take(MAX_TASK_LEN).collect();
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let start_min = start_min.map(|m| m.min(1439));
        let end_min = end_min.map(|m| m.min(1439)).filter(|e| start_min.is_none_or(|s| *e >= s));
        self.tasks.push(Task {
            id,
            text,
            done: false,
            created_unix: now_unix,
            done_unix: None,
            due_day,
            start_min,
            end_min,
            notify_before_min,
            notified: false,
            gcal_id: None,
            gcal_updated: None,
        });
        Some(id)
    }

    /// Insert or update a task synced from Google Calendar.
    /// When `done` is true (e.g. completed on a phone while the laptop was off),
    /// `notified` is forced to true so it never triggers a stale reminder.
    pub fn upsert_from_gcal(
        &mut self,
        gcal_id: &str,
        text: &str,
        due_day: Option<i64>,
        start_min: Option<u16>,
        end_min: Option<u16>,
        done: bool,
        updated: Option<&str>,
        now_unix: i64,
    ) -> Option<u64> {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.gcal_id.as_deref() == Some(gcal_id)) {
            if let (Some(cur), Some(new)) = (t.gcal_updated.as_deref(), updated) {
                if new < cur {
                    return Some(t.id);
                }
            }
            let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !clean.is_empty() {
                t.text = clean.chars().take(MAX_TASK_LEN).collect();
            }
            t.due_day = due_day;
            t.start_min = start_min.map(|m| m.min(1439));
            t.end_min = end_min.map(|m| m.min(1439));
            if done && !t.done {
                t.done = true;
                t.done_unix = Some(now_unix);
                t.notified = true;
            } else if !done && t.done {
                t.done = false;
                t.done_unix = None;
            }
            t.gcal_updated = updated.map(str::to_string);
            return Some(t.id);
        }
        let id = self.add_scheduled(text, now_unix, due_day, start_min, end_min, None)?;
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.gcal_id = Some(gcal_id.to_string());
            t.gcal_updated = updated.map(str::to_string);
            if done {
                t.done = true;
                t.done_unix = Some(now_unix);
                t.notified = true;
            }
        }
        Some(id)
    }

    pub fn toggle(&mut self, id: u64, now_unix: i64) -> bool {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.done = !t.done;
            t.done_unix = if t.done { Some(now_unix) } else { None };
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.tasks.len();
        self.tasks.retain(|t| t.id != id);
        self.tasks.len() != before
    }

    pub fn mark_notified(&mut self, id: u64) {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.notified = true;
        }
    }

    pub fn clear_done(&mut self) -> usize {
        let before = self.tasks.len();
        self.tasks.retain(|t| !t.done);
        before - self.tasks.len()
    }

    pub fn open_count(&self) -> usize {
        self.tasks.iter().filter(|t| !t.done).count()
    }

    /// Tasks completed at or after `day_start_unix`.
    pub fn done_since(&self, day_start_unix: i64) -> usize {
        self.tasks.iter().filter(|t| t.done && t.done_unix.is_some_and(|d| d >= day_start_unix)).count()
    }

    /// "done today / (open + done today)" — e.g. 1/3.
    pub fn today_progress(&self, day_start_unix: i64) -> (usize, usize) {
        let done = self.done_since(day_start_unix);
        (done, done + self.open_count())
    }

    /// Display order: open tasks sorted by due day and start time (unscheduled last),
    /// then today's done tasks.
    pub fn display_order(&self, day_start_unix: i64) -> Vec<&Task> {
        let mut open: Vec<&Task> = self.tasks.iter().filter(|t| !t.done).collect();
        let mut done: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| t.done && t.done_unix.is_some_and(|d| d >= day_start_unix))
            .collect();
        open.sort_by_key(|t| (t.due_day.unwrap_or(i64::MAX), t.start_min.unwrap_or(u16::MAX), t.created_unix, t.id));
        done.sort_by_key(|t| std::cmp::Reverse(t.done_unix));
        open.extend(done);
        open
    }

    /// Tasks belonging to `day`: tasks scheduled for `day`, plus unscheduled
    /// tasks when viewing `today_day`. Open tasks come first, sorted by start time.
    pub fn for_day(&self, day: i64, today_day: i64) -> Vec<&Task> {
        let mut list: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| match t.due_day {
                Some(d) => d == day,
                None => day == today_day,
            })
            .collect();
        list.sort_by_key(|t| (t.done, t.start_min.unwrap_or(u16::MAX), t.created_unix, t.id));
        list
    }

    /// Returns true if `task` should fire a reminder right now.
    /// Completed tasks and already-past tasks never notify.
    pub fn should_notify(task: &Task, now_unix: i64, offset_s: i64) -> bool {
        if task.done || task.notified {
            return false;
        }
        let (Some(day), Some(start_min), Some(before_min)) = (task.due_day, task.start_min, task.notify_before_min) else {
            return false;
        };
        let start_unix = day * 86_400 + i64::from(start_min) * 60 - offset_s;
        let end_unix = task
            .end_min
            .map(|m| day * 86_400 + i64::from(m) * 60 - offset_s)
            .unwrap_or(start_unix + 15 * 60);
        let notify_unix = start_unix - i64::from(before_min) * 60;
        now_unix >= notify_unix && now_unix <= end_unix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_toggle_remove() {
        let mut l = TaskList::default();
        assert_eq!(l.add("   ", 0), None);
        let a = l.add("  buy   milk ", 10).unwrap();
        let b = l.add("ship nexora", 20).unwrap();
        assert_eq!(l.tasks[0].text, "buy milk");
        assert!(l.toggle(a, 100));
        assert_eq!(l.today_progress(50), (1, 2));
        assert_eq!(l.today_progress(200), (0, 1));
        let order: Vec<u64> = l.display_order(50).iter().map(|t| t.id).collect();
        assert_eq!(order, vec![b, a]);
        assert_eq!(l.clear_done(), 1);
        assert!(l.remove(b));
        assert!(!l.remove(b));
    }

    #[test]
    fn truncates_long_text() {
        let mut l = TaskList::default();
        let id = l.add(&"x".repeat(500), 0).unwrap();
        assert_eq!(l.tasks.iter().find(|t| t.id == id).unwrap().text.len(), MAX_TASK_LEN);
    }

    #[test]
    fn ids_survive_default_zero() {
        let mut l = TaskList { tasks: vec![], next_id: 0 };
        assert_eq!(l.add("a", 0), Some(1));
        assert_eq!(l.add("b", 0), Some(2));
    }

    #[test]
    fn scheduled_tasks_sort_by_due_date_and_time() {
        let mut l = TaskList::default();
        let late = l.add_scheduled("Late", 1, Some(100), Some(15 * 60), Some(16 * 60), Some(30)).unwrap();
        let early = l.add_scheduled("Early", 2, Some(100), Some(9 * 60), Some(10 * 60), Some(10)).unwrap();
        let next = l.add_scheduled("Tomorrow", 3, Some(101), Some(8 * 60), None, None).unwrap();
        let unsched = l.add("Someday", 4).unwrap();
        let ids: Vec<u64> = l.display_order(0).iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![early, late, next, unsched]);
        let day_ids: Vec<u64> = l.for_day(100, 100).iter().map(|t| t.id).collect();
        assert_eq!(day_ids, vec![early, late, unsched]);
        let tomorrow_ids: Vec<u64> = l.for_day(101, 100).iter().map(|t| t.id).collect();
        assert_eq!(tomorrow_ids, vec![next]);
    }

    #[test]
    fn completed_or_past_tasks_never_notify() {
        let mut l = TaskList::default();
        let id = l.add_scheduled("Call", 0, Some(100), Some(10 * 60), Some(11 * 60), Some(30)).unwrap();
        let base = 100 * 86_400;
        // 09:29 -> too early; 09:30 -> notify; 11:01 -> past end, skip.
        assert!(!TaskList::should_notify(&l.tasks[0], base + 9 * 3600 + 29 * 60, 0));
        assert!(TaskList::should_notify(&l.tasks[0], base + 9 * 3600 + 30 * 60, 0));
        assert!(!TaskList::should_notify(&l.tasks[0], base + 11 * 3600 + 60, 0));
        // Completed remotely (e.g. phone while laptop was off) -> never notify.
        l.upsert_from_gcal("evt-1", "Phone task", Some(100), Some(10 * 60), Some(11 * 60), true, Some("2026-12-19T05:00:00Z"), base);
        let remote = l.tasks.iter().find(|t| t.gcal_id.as_deref() == Some("evt-1")).unwrap();
        assert!(remote.done);
        assert!(remote.notified);
        assert!(!TaskList::should_notify(remote, base + 9 * 3600 + 30 * 60, 0));
        l.toggle(id, base);
        assert!(!TaskList::should_notify(&l.tasks[0], base + 9 * 3600 + 30 * 60, 0));
    }
}
