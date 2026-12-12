//! What the checker hands the executor.
//!
//! A plan node is a selection node that has been resolved against the schema.
//! The executor walks plans and nothing else, so a node the checker did not
//! see cannot be scheduled.

// Only the executor reads a plan.
#![cfg_attr(not(feature = "exec"), allow(dead_code))]

use crate::schema::{self, Bound, Builtin, Name, TypeId};
use crate::wire::{ErrorCode, Value};

use super::Window;

/// Why the checker refused a node: the code and message of its slot error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Selection(String),
    Request(String),
}

impl Refused {
    /// The node breaks a rule of selections.
    pub fn selection(message: impl Into<String>) -> Self {
        Self::Selection(message.into())
    }

    /// The node is a legal call with a value the schema does not accept.
    pub fn request(message: impl Into<String>) -> Self {
        Self::Request(message.into())
    }

    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Selection(_) => ErrorCode::BadSelection,
            Self::Request(_) => ErrorCode::BadRequest,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Selection(message) | Self::Request(message) => message,
        }
    }
}

/// One selected key.
#[derive(Clone, Debug)]
pub(crate) struct Planned {
    pub key: String,
    pub node: Node,
}

impl Planned {
    /// The schema member this key selects. `None` for a refused node.
    pub fn field(&self) -> Option<&Field> {
        match &self.node {
            Node::Field(field) => Some(field),
            Node::Refused(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Node {
    /// The checker refused this node. It is a slot error and nothing beneath it runs.
    Refused(Refused),
    Field(Box<Field>),
}

/// A selected member that passed every check.
#[derive(Clone, Debug)]
pub(crate) struct Field {
    /// The member as the schema declares it.
    pub declared: schema::Field,
    /// Arguments as sent, plus schema defaults for the ones that were omitted.
    pub args: Vec<(String, Value)>,
    /// Only a write needs a stable identity across retries.
    pub write: Option<Write>,
    pub select: Select,
}

#[derive(Clone, Debug)]
pub(crate) struct Write {
    /// Response keys, including aliases but never list positions.
    pub path: String,
    /// Arguments as sent, in name order, without defaults.
    pub sent: Vec<(String, Value)>,
}

impl Write {
    pub(super) fn new(path: String, args: &[(String, Value)]) -> Self {
        let mut sent = args
            .iter()
            .map(|(name, value)| (name.clone(), value.canonical()))
            .collect::<Vec<_>>();
        sent.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Self { path, sent }
    }
}

impl Field {
    /// The window a resolver of this member may load. `None` when it is not a list.
    pub fn window(&self) -> Option<Window> {
        match self.select {
            Select::One(_) => None,
            Select::List { window, .. } => Some(window),
        }
    }
}

/// What a member yields, and what is selected of it.
#[derive(Clone, Debug)]
pub(crate) enum Select {
    /// One value.
    One(Shape),
    /// A list. Only a list has a window.
    List {
        window: Window,
        /// The bound the schema declares for the list.
        bound: Bound,
        /// What is selected of each element.
        each: Shape,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum Shape {
    Scalar(Builtin),
    Object {
        id: TypeId,
        name: Name,
        fields: Vec<Planned>,
    },
    /// A struct selected with `true` needs its type to authorize every member.
    WholeStruct(TypeId),
    /// A projection of a struct.
    Fields(Vec<Planned>),
    Enum(Variants),
}

#[derive(Clone, Debug)]
pub(crate) enum Variants {
    Tag,
    /// `$on`: the active variant of a data enum is rendered, listed or not.
    On(Vec<Branch>),
    /// Path access into a data enum: every named branch is rendered, and a
    /// branch of another variant is `conflict`.
    Paths(Vec<Branch>),
}

#[derive(Clone, Debug)]
pub(crate) struct Branch {
    pub key: String,
    pub variant: String,
    pub body: BranchBody,
}

#[derive(Clone, Debug)]
pub(crate) enum BranchBody {
    Refused(Refused),
    /// `true`: the tag only.
    Tag,
    Fields(Vec<Planned>),
}
