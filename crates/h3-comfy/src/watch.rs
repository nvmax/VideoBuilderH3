//! When a wait gives up on a prompt that can no longer finish: ComfyUI died, or it was restarted and never heard of it.
//! Silence alone never counts, since ComfyUI can stop answering while it loads a model.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::process;

/// How sure a wait has to be.
#[derive(Debug, Clone, Copy)]
pub struct WatchRules {
    /// How often the process list is read while ComfyUI refuses connections.
    pub process_check_every: Duration,
    /// ComfyUI is dead after this many checks in a row without its process, spread over at least `dead_after`.
    pub dead_checks: u32,
    pub dead_after: Duration,
    /// How often the queue is read while the history has nothing yet.
    pub queue_check_every: Duration,
    /// The prompt is lost after this many reads in a row without it, spread over at least `missing_after`.
    pub missing_checks: u32,
    pub missing_after: Duration,
    /// Whether a ComfyUI process serves the port. Tests give their own answer.
    pub alive: fn(u16) -> bool,
}

impl Default for WatchRules {
    fn default() -> Self {
        Self {
            process_check_every: Duration::from_secs(15),
            dead_checks: 3,
            dead_after: Duration::from_secs(90),
            queue_check_every: Duration::from_secs(5),
            missing_checks: 3,
            missing_after: Duration::from_secs(15),
            alive: |port| !process::find_processes(port).is_empty(),
        }
    }
}

/// A run of the same bad answer: when it began and how often it was seen.
#[derive(Debug, Default)]
struct Streak(Option<(Instant, u32)>);

impl Streak {
    fn add(&mut self, now: Instant, checks: u32, span: Duration) -> bool {
        let (since, seen) = self.0.unwrap_or((now, 0));
        self.0 = Some((since, seen + 1));
        seen + 1 >= checks && now.duration_since(since) >= span
    }
}

/// What one wait has seen so far.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    gone: Streak,
    missing: Streak,
    next_process_check: Option<Instant>,
    next_queue_check: Option<Instant>,
}

fn due(next: &mut Option<Instant>, now: Instant, every: Duration) -> bool {
    if next.is_some_and(|at| now < at) {
        return false;
    }
    *next = Some(now + every);
    true
}

impl Watch {
    pub(crate) fn queue_check_due(&mut self, rules: &WatchRules, now: Instant) -> bool {
        due(&mut self.next_queue_check, now, rules.queue_check_every)
    }

    pub(crate) fn process_check_due(&mut self, rules: &WatchRules, now: Instant) -> bool {
        due(&mut self.next_process_check, now, rules.process_check_every)
    }

    /// ComfyUI answered and still has the prompt, or its process is there: start counting again.
    pub(crate) fn fine(&mut self) {
        self.gone = Streak::default();
        self.missing = Streak::default();
    }

    /// The process was not found. `true` once that is certain.
    pub(crate) fn no_process(&mut self, rules: &WatchRules, now: Instant) -> bool {
        self.gone.add(now, rules.dead_checks, rules.dead_after)
    }

    /// ComfyUI answered without the prompt in its queue or history. `true` once that is certain.
    pub(crate) fn prompt_missing(&mut self, rules: &WatchRules, now: Instant) -> bool {
        self.gone = Streak::default();
        self.missing.add(now, rules.missing_checks, rules.missing_after)
    }
}

/// Whether `/queue` lists the prompt as running or waiting. `None` when the answer is not a queue.
pub(crate) fn listed(queue: &Value, prompt_id: &str) -> Option<bool> {
    let list = |key: &str| queue.get(key).and_then(Value::as_array);
    let (running, pending) = (list("queue_running")?, list("queue_pending")?);
    Some(running.iter().chain(pending).any(|item| item.get(1).and_then(Value::as_str) == Some(prompt_id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_dead_comfyui_needs_several_checks_over_time() {
        let rules = WatchRules::default();
        let start = Instant::now();
        let mut watch = Watch::default();
        assert!(!watch.no_process(&rules, start));
        assert!(!watch.no_process(&rules, start + Duration::from_secs(45)));
        assert!(watch.no_process(&rules, start + Duration::from_secs(90)));
        // One good answer starts the count again.
        watch.fine();
        assert!(!watch.no_process(&rules, start + Duration::from_secs(105)));
        assert!(!watch.no_process(&rules, start + Duration::from_secs(300)), "two checks are not three");
    }

    #[test]
    fn a_queue_answer_without_the_lists_says_nothing() {
        let queue = json!({"queue_running": [[0, "a", {}, {}, []]], "queue_pending": [[1, "b", {}, {}, []]]});
        assert_eq!(listed(&queue, "a"), Some(true));
        assert_eq!(listed(&queue, "b"), Some(true));
        assert_eq!(listed(&queue, "c"), Some(false));
        assert_eq!(listed(&json!({}), "a"), None);
    }
}
