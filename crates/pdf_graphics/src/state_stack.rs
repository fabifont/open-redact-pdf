/// The `q` / `Q` save stack every content-stream walker uses, whatever
/// state that walker tracks.
///
/// The one question the walkers used to answer separately is what an
/// unmatched `Q` does. [`StateStack::resetting_to`] records the answer the
/// content-stream walkers give today, a jump back to a fixed state;
/// [`StateStack::new`] leaves the current state alone, which is what
/// renderers do (PDF 32000-1 § 8.4.2).
#[derive(Debug, Clone)]
pub struct StateStack<T> {
    saved: Vec<T>,
    underflow: Option<T>,
}

impl<T: Clone> StateStack<T> {
    /// An empty stack on which an unmatched `Q` changes nothing.
    pub fn new() -> Self {
        Self {
            saved: Vec::new(),
            underflow: None,
        }
    }

    /// An empty stack on which an unmatched `Q` yields `state`.
    pub fn resetting_to(state: T) -> Self {
        Self {
            saved: Vec::new(),
            underflow: Some(state),
        }
    }

    /// `q`: saves `state`.
    pub fn push(&mut self, state: T) {
        self.saved.push(state);
    }

    /// `Q`: the state to restore, or `None` when the current one stays.
    pub fn pop(&mut self) -> Option<T> {
        self.saved.pop().or_else(|| self.underflow.clone())
    }
}

impl<T: Clone> Default for StateStack<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::StateStack;

    #[test]
    fn restores_in_reverse_order() {
        let mut stack = StateStack::new();
        stack.push(1);
        stack.push(2);
        assert_eq!(stack.pop(), Some(2));
        assert_eq!(stack.pop(), Some(1));
    }

    #[test]
    fn underflow_keeps_the_current_state_unless_a_reset_was_asked_for() {
        assert_eq!(StateStack::<i32>::new().pop(), None);

        let mut resetting = StateStack::resetting_to(0);
        resetting.push(1);
        assert_eq!(resetting.pop(), Some(1));
        assert_eq!(resetting.pop(), Some(0));
        assert_eq!(resetting.pop(), Some(0));
    }
}
