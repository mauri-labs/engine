//! Deterministic bounded objective sequencer for ordered tours and score targets.
//!
//! Hosts feed same-tick [`Input::Point`] / [`Input::Score`] events first, then one
//! 60 Hz [`Input::Tick`]. Completing a goal on the deadline tick succeeds; expiry
//! applies only while the mission is still active. Terminal [`Status`] values
//! ignore later input.

const MAX_POINTS: usize = 4096;
const MAX_ROUNDS: u16 = 100;

/// Mission completion rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Goal {
    /// Visit `points` in order, repeating the sequence `rounds` times.
    Ordered { points: Vec<u32>, rounds: u16 },
    /// Accumulate score until `target` is reached. Requires a deadline.
    Score { target: u32 },
}

/// Authored objective with an optional tick deadline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mission {
    pub goal: Goal,
    pub deadline: Option<u32>,
}

/// Host event applied to a live mission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Point(u32),
    Score(u32),
    Tick,
}

/// Mission outcome. [`Status::Success`] and [`Status::Expired`] are terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Success,
    Expired,
}

/// Runtime progress for one validated [`Mission`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    goal: Goal,
    deadline: Option<u32>,
    status: Status,
    next_index: usize,
    completed_rounds: u16,
    score: u32,
    elapsed: u32,
}

impl Progress {
    /// Validate `mission` and start at the first ordered point or zero score.
    pub fn new(mission: Mission) -> Result<Self, String> {
        validate(&mission)?;
        Ok(Self {
            goal: mission.goal,
            deadline: mission.deadline,
            status: Status::Active,
            next_index: 0,
            completed_rounds: 0,
            score: 0,
            elapsed: 0,
        })
    }

    /// Apply one host event and return the resulting status.
    pub fn apply(&mut self, input: Input) -> Status {
        if self.status != Status::Active {
            return self.status;
        }
        match input {
            Input::Point(id) => self.apply_point(id),
            Input::Score(delta) => self.apply_score(delta),
            Input::Tick => self.apply_tick(),
        }
        self.status
    }

    /// Current mission status.
    pub fn status(&self) -> Status {
        self.status
    }

    /// Next required ordered point, or `None` when finished or on a score goal.
    pub fn next_point(&self) -> Option<u32> {
        if self.status != Status::Active {
            return None;
        }
        match &self.goal {
            Goal::Ordered { points, .. } => points.get(self.next_index).copied(),
            Goal::Score { .. } => None,
        }
    }

    /// Accumulated saturating score. Ordered goals stay at zero.
    pub fn score(&self) -> u32 {
        self.score
    }

    /// Completed ordered rounds. Score goals stay at zero.
    pub fn rounds(&self) -> u16 {
        self.completed_rounds
    }

    /// Logical 60 Hz ticks applied since start.
    pub fn elapsed(&self) -> u32 {
        self.elapsed
    }

    fn apply_point(&mut self, id: u32) {
        let (expected, len, rounds) = match &self.goal {
            Goal::Ordered { points, rounds } => {
                (points.get(self.next_index).copied(), points.len(), *rounds)
            }
            Goal::Score { .. } => return,
        };
        if expected != Some(id) {
            return;
        }
        self.next_index += 1;
        if self.next_index < len {
            return;
        }
        self.completed_rounds = self.completed_rounds.saturating_add(1);
        if self.completed_rounds >= rounds {
            self.status = Status::Success;
        } else {
            self.next_index = 0;
        }
    }

    fn apply_score(&mut self, delta: u32) {
        let Goal::Score { target } = &self.goal else {
            return;
        };
        let target = *target;
        self.score = self.score.saturating_add(delta);
        if self.score >= target {
            self.status = Status::Success;
        }
    }

    fn apply_tick(&mut self) {
        self.elapsed = self.elapsed.saturating_add(1);
        if let Some(deadline) = self.deadline {
            if self.elapsed >= deadline && self.status == Status::Active {
                self.status = Status::Expired;
            }
        }
    }
}

fn validate(mission: &Mission) -> Result<(), String> {
    if let Some(deadline) = mission.deadline {
        if deadline == 0 {
            return Err("invalid timer".into());
        }
    }
    match &mission.goal {
        Goal::Ordered { points, rounds } => {
            if points.is_empty() {
                return Err("ordered points must not be empty".into());
            }
            if points.len() > MAX_POINTS {
                return Err("too many points".into());
            }
            if *rounds == 0 || *rounds > MAX_ROUNDS {
                return Err("rounds must be 1..=100".into());
            }
            for pair in points.windows(2) {
                if pair[0] == pair[1] {
                    return Err("adjacent duplicate points".into());
                }
            }
            if points.len() > 1 && points.first() == points.last() {
                return Err("repeated end=start".into());
            }
            Ok(())
        }
        Goal::Score { target } => {
            if *target == 0 {
                return Err("score target must be positive".into());
            }
            if mission.deadline.is_none() {
                return Err("score goal requires a deadline".into());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ordered(points: Vec<u32>, rounds: u16, deadline: Option<u32>) -> Mission {
        Mission {
            goal: Goal::Ordered { points, rounds },
            deadline,
        }
    }

    fn score_mission(target: u32, deadline: Option<u32>) -> Mission {
        Mission {
            goal: Goal::Score { target },
            deadline,
        }
    }

    fn visit(progress: &mut Progress, id: u32) -> Status {
        progress.apply(Input::Point(id))
    }

    fn tick(progress: &mut Progress) -> Status {
        progress.apply(Input::Tick)
    }

    #[test]
    fn ring_repeats_points_until_rounds_complete() {
        let mut progress = Progress::new(ordered(vec![10, 20, 30], 2, None)).unwrap();
        assert_eq!(progress.status(), Status::Active);
        assert_eq!(progress.next_point(), Some(10));
        assert_eq!(progress.rounds(), 0);
        assert_eq!(progress.elapsed(), 0);
        assert_eq!(progress.score(), 0);

        assert_eq!(visit(&mut progress, 20), Status::Active);
        assert_eq!(progress.next_point(), Some(10));

        assert_eq!(visit(&mut progress, 10), Status::Active);
        assert_eq!(progress.next_point(), Some(20));
        assert_eq!(visit(&mut progress, 20), Status::Active);
        assert_eq!(progress.next_point(), Some(30));
        assert_eq!(visit(&mut progress, 30), Status::Active);
        assert_eq!(progress.rounds(), 1);
        assert_eq!(progress.next_point(), Some(10));
        assert_eq!(progress.status(), Status::Active);

        assert_eq!(visit(&mut progress, 10), Status::Active);
        assert_eq!(visit(&mut progress, 20), Status::Active);
        assert_eq!(visit(&mut progress, 30), Status::Success);
        assert_eq!(progress.rounds(), 2);
        assert_eq!(progress.next_point(), None);
        assert_eq!(progress.status(), Status::Success);
    }

    #[test]
    fn one_way_timed_tour_succeeds_before_deadline() {
        let mut progress = Progress::new(ordered(vec![1, 2, 4], 1, Some(8))).unwrap();
        assert_eq!(progress.next_point(), Some(1));

        assert_eq!(visit(&mut progress, 1), Status::Active);
        assert_eq!(tick(&mut progress), Status::Active);
        assert_eq!(progress.elapsed(), 1);

        assert_eq!(visit(&mut progress, 3), Status::Active);
        assert_eq!(progress.next_point(), Some(2));
        assert_eq!(visit(&mut progress, 2), Status::Active);
        assert_eq!(tick(&mut progress), Status::Active);

        assert_eq!(visit(&mut progress, 4), Status::Success);
        assert_eq!(tick(&mut progress), Status::Success);
        assert_eq!(progress.rounds(), 1);
        assert_eq!(progress.next_point(), None);
        assert_eq!(progress.elapsed(), 2);
        assert_eq!(progress.status(), Status::Success);
    }

    #[test]
    fn no_route_target_accumulates_saturating_score() {
        let mut progress = Progress::new(score_mission(10, Some(30))).unwrap();
        assert_eq!(progress.next_point(), None);
        assert_eq!(progress.rounds(), 0);
        assert_eq!(progress.score(), 0);

        assert_eq!(progress.apply(Input::Point(1)), Status::Active);
        assert_eq!(progress.score(), 0);

        assert_eq!(progress.apply(Input::Score(4)), Status::Active);
        assert_eq!(progress.score(), 4);
        assert_eq!(progress.apply(Input::Score(6)), Status::Success);
        assert_eq!(progress.score(), 10);
        assert_eq!(progress.next_point(), None);

        let mut capped = Progress::new(score_mission(u32::MAX, Some(4))).unwrap();
        assert_eq!(capped.apply(Input::Score(u32::MAX - 1)), Status::Active);
        assert_eq!(capped.apply(Input::Score(8)), Status::Success);
        assert_eq!(capped.score(), u32::MAX);
    }

    #[test]
    fn timeout_expires_after_deadline_ticks() {
        let mut tour = Progress::new(ordered(vec![7, 8], 1, Some(3))).unwrap();
        assert_eq!(visit(&mut tour, 7), Status::Active);
        assert_eq!(tick(&mut tour), Status::Active);
        assert_eq!(tick(&mut tour), Status::Active);
        assert_eq!(tour.elapsed(), 2);
        assert_eq!(tick(&mut tour), Status::Expired);
        assert_eq!(tour.status(), Status::Expired);
        assert_eq!(tour.next_point(), None);
        assert_eq!(visit(&mut tour, 8), Status::Expired);
        assert_eq!(tick(&mut tour), Status::Expired);
        assert_eq!(tour.elapsed(), 3);
        assert_eq!(tour.rounds(), 0);

        let mut hunt = Progress::new(score_mission(5, Some(2))).unwrap();
        assert_eq!(hunt.apply(Input::Score(1)), Status::Active);
        assert_eq!(tick(&mut hunt), Status::Active);
        assert_eq!(tick(&mut hunt), Status::Expired);
        assert_eq!(hunt.score(), 1);
    }

    #[test]
    fn success_wins_deadline_tie_and_finish_is_terminal() {
        let mut tour = Progress::new(ordered(vec![9], 1, Some(1))).unwrap();
        assert_eq!(visit(&mut tour, 9), Status::Success);
        assert_eq!(tick(&mut tour), Status::Success);
        assert_eq!(tour.elapsed(), 0);
        assert_eq!(visit(&mut tour, 9), Status::Success);

        let mut hunt = Progress::new(score_mission(3, Some(1))).unwrap();
        assert_eq!(hunt.apply(Input::Score(3)), Status::Success);
        assert_eq!(tick(&mut hunt), Status::Success);
        assert_eq!(hunt.apply(Input::Score(10)), Status::Success);
        assert_eq!(hunt.score(), 3);
        assert_eq!(hunt.elapsed(), 0);
    }

    #[test]
    fn invalid_missions_are_rejected() {
        assert!(Progress::new(ordered(vec![], 1, None)).is_err());
        assert!(Progress::new(ordered(vec![1, 1, 2], 1, None)).is_err());
        assert!(Progress::new(ordered(vec![1, 2, 1], 1, None)).is_err());
        assert!(Progress::new(ordered(vec![1, 2], 0, None)).is_err());
        assert!(Progress::new(ordered(vec![1, 2], 101, None)).is_err());
        assert!(Progress::new(ordered(vec![1], 1, Some(0))).is_err());
        assert!(Progress::new(score_mission(0, Some(10))).is_err());
        assert!(Progress::new(score_mission(5, None)).is_err());
        assert!(Progress::new(score_mission(5, Some(0))).is_err());

        let too_many: Vec<u32> = (0..4097).map(|i| (i % 2) as u32).collect();
        assert!(Progress::new(ordered(too_many, 1, None)).is_err());

        let max_ok: Vec<u32> = (0..4096).map(|i| (i % 2) as u32).collect();
        assert!(Progress::new(ordered(max_ok, 1, None)).is_ok());
        assert!(Progress::new(ordered(vec![4], 100, Some(1))).is_ok());
        assert!(Progress::new(score_mission(1, Some(1))).is_ok());
    }

    #[test]
    fn single_point_rounds_and_ignored_cross_inputs() {
        let mut progress = Progress::new(ordered(vec![5], 2, None)).unwrap();
        assert_eq!(progress.apply(Input::Score(9)), Status::Active);
        assert_eq!(progress.score(), 0);
        assert_eq!(tick(&mut progress), Status::Active);
        assert_eq!(progress.elapsed(), 1);
        assert_eq!(visit(&mut progress, 5), Status::Active);
        assert_eq!(progress.rounds(), 1);
        assert_eq!(progress.next_point(), Some(5));
        assert_eq!(visit(&mut progress, 5), Status::Success);
        assert_eq!(progress.rounds(), 2);
        assert_eq!(progress.next_point(), None);

        let mut hunt = Progress::new(score_mission(4, Some(8))).unwrap();
        assert_eq!(visit(&mut hunt, 5), Status::Active);
        assert_eq!(hunt.score(), 0);
        assert_eq!(hunt.apply(Input::Score(4)), Status::Success);
    }
}
