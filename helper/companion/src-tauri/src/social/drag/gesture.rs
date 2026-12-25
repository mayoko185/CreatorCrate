//! Decides when a press of the mouse button becomes a drag.
//!
//! What the page says and what GTK sees arrive independently: the page can only react to a
//! press after GTK has passed it on.

pub struct Gesture<S> {
    /// Where the button went down, while it is still down and hasn't started a drag.
    pressed_at: Option<(f64, f64)>,
    armed: Option<S>,
    /// The press that the page last reported.
    latest: u64,
}

impl<S> Default for Gesture<S> {
    fn default() -> Self {
        Self {
            pressed_at: None,
            armed: None,
            latest: 0,
        }
    }
}

impl<S> Gesture<S> {
    pub fn pressed(&mut self, x: f64, y: f64) {
        self.pressed_at = Some((x, y));
        self.armed = None;
    }

    /// The button is up, or this press can't become a drag any more.
    pub fn ended(&mut self) {
        self.pressed_at = None;
        self.armed = None;
    }

    /// The page says what its press number `press` would drag: nothing if it wasn't on a file.
    /// Reports may overtake each other, so older ones than the latest are ignored.
    pub fn arm(&mut self, press: u64, selection: Option<S>) {
        if press <= self.latest {
            return;
        }
        self.latest = press;
        if self.pressed_at.is_some() {
            self.armed = selection;
        }
    }

    /// The pointer moved. Returns what to drag and where the press was, once per press, as
    /// soon as `is_far_enough` from there. Until the page has reported the press this waits
    /// for the next movement.
    pub fn moved(&mut self, is_far_enough: impl FnOnce(f64, f64) -> bool) -> Option<(S, f64, f64)> {
        let (x, y) = self.pressed_at?;
        if self.armed.is_none() || !is_far_enough(x, y) {
            return None;
        }
        self.pressed_at = None;
        self.armed.take().map(|selection| (selection, x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_starts_once_after_enough_movement() {
        let mut gesture = Gesture::default();
        gesture.pressed(10.0, 20.0);
        gesture.arm(1, Some("a"));
        assert_eq!(gesture.moved(|_, _| false), None);
        assert_eq!(
            gesture.moved(|x, y| (x, y) == (10.0, 20.0)),
            Some(("a", 10.0, 20.0))
        );
        assert_eq!(gesture.moved(|_, _| true), None);
    }

    #[test]
    fn a_slow_page_only_delays_the_drag() {
        let mut gesture = Gesture::default();
        gesture.pressed(0.0, 0.0);
        assert_eq!(gesture.moved(|_, _| true), None);
        gesture.arm(1, Some("a"));
        assert!(gesture.moved(|_, _| true).is_some());
    }

    #[test]
    fn nothing_starts_without_a_press_on_a_file() {
        let mut gesture = Gesture::default();
        // Arrives after the button is up again.
        gesture.arm(1, Some("late"));
        assert_eq!(gesture.moved(|_, _| true), None);
        gesture.pressed(0.0, 0.0);
        assert_eq!(gesture.moved(|_, _| true), None);
        gesture.arm(2, None);
        assert_eq!(gesture.moved(|_, _| true), None);
        gesture.pressed(0.0, 0.0);
        gesture.arm(3, Some("a"));
        gesture.ended();
        assert_eq!(gesture.moved(|_, _| true), None);
    }

    #[test]
    fn the_latest_press_decides() {
        let mut gesture = Gesture::default();
        gesture.pressed(0.0, 0.0);
        gesture.arm(2, None);
        gesture.arm(1, Some("old"));
        assert_eq!(gesture.moved(|_, _| true), None);
    }
}
