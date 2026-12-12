//! List windows: what a selection asks of a list, and what a resolver may load.

use crate::wire::Value;

/// A `$slice` window: `[start, end)`. `end` is never below `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    start: u64,
    end: u64,
}

impl Slice {
    /// `[start, end)`. `None` when `end` is below `start`.
    pub fn new(start: u64, end: u64) -> Option<Self> {
        (start <= end).then_some(Self { start, end })
    }

    /// The first index.
    pub fn start(self) -> u64 {
        self.start
    }

    /// One past the last index.
    pub fn end(self) -> u64 {
        self.end
    }

    /// The number of elements the window asks for.
    pub fn len(self) -> u64 {
        self.end - self.start
    }

    /// True for `[n, n)`.
    pub fn is_empty(self) -> bool {
        self.end == self.start
    }

    /// Read `[start, end]`: two integers that are not negative, in order.
    pub(super) fn from_value(value: &Value) -> Option<Self> {
        let Value::Array(items) = value else {
            return None;
        };
        let [start, end] = items.as_slice() else {
            return None;
        };
        let start = u64::try_from(start.as_int()?).ok()?;
        let end = u64::try_from(end.as_int()?).ok()?;
        Self::new(start, end)
    }
}

/// `$at` or `$slice`: the part of a list a selection node asks for. A node
/// carries at most one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// `$at`: the element at this index.
    At(u64),
    /// `$slice`: the elements of this window.
    Slice(Slice),
}

/// How much of a list a resolver may load. Only a list field has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    /// `$at`: the element at this index.
    At(u64),
    /// `$slice`: the elements of this window.
    Slice(Slice),
    /// A `@bounded` list selected whole.
    All {
        /// The bound the schema declares.
        bound: u32,
    },
}

impl Window {
    /// The most elements this window covers.
    pub fn limit(self) -> u64 {
        match self {
            Self::At(_) => 1,
            Self::Slice(slice) => slice.len(),
            Self::All { bound } => u64::from(bound),
        }
    }

    /// The elements of a list that is held whole which this window covers.
    /// A resolver that has the whole list in memory windows it with this.
    pub fn of<T>(self, items: Vec<T>) -> Vec<T> {
        let (skip, take) = match self {
            Self::At(index) => (index, 1),
            Self::Slice(slice) => (slice.start(), slice.len()),
            Self::All { .. } => return items,
        };
        let skip = usize::try_from(skip).unwrap_or(usize::MAX);
        let take = usize::try_from(take).unwrap_or(usize::MAX);
        items.into_iter().skip(skip).take(take).collect()
    }
}

impl From<Part> for Window {
    fn from(part: Part) -> Self {
        match part {
            Part::At(index) => Self::At(index),
            Part::Slice(slice) => Self::Slice(slice),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(start: u64, end: u64) -> Slice {
        Slice::new(start, end).unwrap()
    }

    #[test]
    fn a_slice_never_ends_before_it_starts() {
        assert_eq!(Slice::new(3, 2), None);
        assert_eq!(slice(2, 2).len(), 0);
        assert!(slice(2, 2).is_empty());
        assert_eq!(slice(0, u64::MAX).len(), u64::MAX);
        let ints = |start, end| Value::Array(vec![Value::Int(start), Value::Int(end)]);
        assert_eq!(Slice::from_value(&ints(1, 3)), Some(slice(1, 3)));
        assert_eq!(Slice::from_value(&ints(3, 1)), None);
        assert_eq!(Slice::from_value(&ints(-1, 3)), None);
        assert_eq!(Slice::from_value(&Value::Array(vec![Value::Int(1)])), None);
        assert_eq!(Slice::from_value(&Value::Int(1)), None);
    }

    #[test]
    fn a_window_cuts_a_list_that_is_held_whole() {
        let items = || vec![10, 11, 12, 13];
        assert_eq!(Window::At(2).of(items()), [12]);
        assert_eq!(Window::At(9).of(items()), [0; 0]);
        assert_eq!(Window::Slice(slice(1, 3)).of(items()), [11, 12]);
        assert_eq!(Window::Slice(slice(3, 9)).of(items()), [13]);
        assert_eq!(Window::Slice(slice(2, 2)).of(items()), [0; 0]);
        assert_eq!(Window::All { bound: 8 }.of(items()), items());
        assert_eq!(Window::At(7).limit(), 1);
        assert_eq!(Window::Slice(slice(1, 3)).limit(), 2);
        assert_eq!(Window::All { bound: 8 }.limit(), 8);
    }
}
