/// The `q` / `Q` save stack every content-stream walker uses, whatever
/// state that walker tracks.
///
/// Each content stream gets a stack of its own, a Form XObject included, so
/// a stream can only restore what it saved itself. An unmatched `Q` is not
/// legal (ISO 32000-1 8.4.2). Ghostscript, poppler and pdf.js all ignore it,
/// and so does this stack.
#[derive(Debug, Clone)]
pub struct StateStack<T> {
    saved: Vec<T>,
}

impl<T> StateStack<T> {
    pub fn new() -> Self {
        Self { saved: Vec::new() }
    }

    /// The same as [`StateStack::new`]; `state` is not used.
    pub fn resetting_to(_state: T) -> Self {
        Self::new()
    }

    /// `q`: saves `state`.
    pub fn push(&mut self, state: T) {
        self.saved.push(state);
    }

    /// `Q`: the state to restore, or `None` when the current one stays.
    pub fn pop(&mut self) -> Option<T> {
        self.saved.pop()
    }
}

impl<T> Default for StateStack<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::StateStack;

    #[test]
    fn restores_in_reverse_order_and_ignores_an_unmatched_restore() {
        let mut stack = StateStack::new();
        stack.push(1);
        stack.push(2);
        assert_eq!(stack.pop(), Some(2));
        assert_eq!(stack.pop(), Some(1));
        assert_eq!(stack.pop(), None);
        stack.push(3);
        assert_eq!(stack.pop(), Some(3));
    }
}
