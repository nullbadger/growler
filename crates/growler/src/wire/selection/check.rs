use crate::schema::{Bound, Field, ResolvedType, Schema, TypeDef, TypeId, Variant};
use crate::wire::{Error, ErrorCode, Mode, Request, Value};

use super::{
    plan::{self, Branch, BranchBody, Planned, Refused, Select, Shape, Variants},
    Asked, Body, Node, Part, Selected, Window,
};

/// A request that has passed the envelope checks, planned against a schema.
///
/// The executor runs this plan and nothing else. It carries the schema it was
/// made for and what the executor needs of the request, so a plan cannot run
/// against another schema or under another request. Refused nodes stay in it
/// as slot failures.
#[derive(Clone, Debug)]
pub struct Checked {
    schema: Schema,
    id: String,
    mode: Mode<Keyed>,
    cost: u64,
    slots: Vec<Refusal>,
    root: Vec<Planned>,
}

/// An idempotency key, and the canonical form of the selection it was sent with.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "exec"), allow(dead_code))]
pub(crate) struct Keyed {
    pub key: String,
    pub selection: Value,
}

impl Checked {
    /// The id of the request, echoed in its response.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The schema the selection was checked against.
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// True when the request asked for a live call.
    pub fn is_live(&self) -> bool {
        matches!(self.mode, Mode::Live)
    }

    /// The static cost the checker charged: an upper bound on the resolver
    /// calls the selection can schedule.
    pub fn cost(&self) -> u64 {
        self.cost
    }

    /// The nodes the checker refused. Each becomes a slot error; the rest of the call runs.
    pub fn slots(&self) -> &[Refusal] {
        &self.slots
    }

    /// True when no node was refused.
    pub fn is_clean(&self) -> bool {
        self.slots.is_empty()
    }

    #[cfg(feature = "exec")]
    pub(crate) fn mode(&self) -> &Mode<Keyed> {
        &self.mode
    }

    #[cfg_attr(not(feature = "exec"), allow(dead_code))]
    pub(crate) fn root(&self) -> &[Planned] {
        &self.root
    }
}

/// A selection node the checker refused, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    path: String,
    refused: Refused,
}

impl Refusal {
    /// The response keys from `$root` down to the node, joined with `.`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The code of the slot error: `bad_selection`, or `bad_request` for an
    /// argument value the schema does not accept.
    pub fn code(&self) -> ErrorCode {
        self.refused.code()
    }

    /// The rule the node breaks.
    pub fn message(&self) -> &str {
        self.refused.message()
    }
}

/// Checks a request against a schema and plans its execution.
pub struct Checker<'a> {
    schema: &'a Schema,
}

impl<'a> Checker<'a> {
    /// A checker for `schema`.
    pub fn new(schema: &'a Schema) -> Self {
        Self { schema }
    }

    /// Check every node, price the selection, and plan it. `Err` is an envelope failure:
    /// nothing of the request runs. Nodes that are wrong on their own are recorded as slot failures.
    pub fn check(&self, request: &Request) -> Result<Checked, Error> {
        if request.select().fields().is_empty() {
            return Err(Error::envelope(ErrorCode::BadSelection, "empty selection"));
        }
        let limits = self.schema.limits();
        let mut walk = Walk {
            schema: self.schema,
            slots: Vec::new(),
            nodes: 0,
            mutate: false,
            cost: 0,
        };
        let top = At {
            window: 1,
            depth: 0,
            path: "",
        };
        let root = walk.members(Scope::Root, request.select().fields(), top)?;
        let mode = match request.mode() {
            Mode::Live if walk.mutate => {
                return Err(Error::envelope(
                    ErrorCode::BadSelection,
                    "a live request cannot contain @mutate",
                ));
            }
            Mode::Live => Mode::Live,
            // A @mutate without a key is allowed. The client must not retry it.
            Mode::Unary { key: Some(_) } if !walk.mutate => {
                return Err(Error::envelope(
                    ErrorCode::BadRequest,
                    "idempotency requires a @mutate method",
                ));
            }
            Mode::Unary { key } => Mode::Unary {
                key: key.as_ref().map(|key| Keyed {
                    key: key.clone(),
                    selection: request.select().canonical(),
                }),
            },
        };
        if walk.cost > u64::from(limits.cost) {
            return Err(Error::envelope(
                ErrorCode::BadSelection,
                format!("selection cost {} exceeds {}", walk.cost, limits.cost),
            ));
        }
        if matches!(mode, Mode::Live) && walk.cost > u64::from(limits.live_cost) {
            return Err(Error::envelope(
                ErrorCode::BadSelection,
                format!(
                    "live selection cost {} exceeds {}",
                    walk.cost, limits.live_cost
                ),
            ));
        }
        Ok(Checked {
            schema: self.schema.clone(),
            id: request.id().to_owned(),
            mode,
            cost: walk.cost,
            slots: walk.slots,
            root,
        })
    }
}

type Args = Vec<(String, Value)>;

struct Walk<'a> {
    schema: &'a Schema,
    slots: Vec<Refusal>,
    nodes: u32,
    mutate: bool,
    cost: u64,
}

/// Where a key is looked up.
#[derive(Clone, Copy)]
enum Scope<'a> {
    Root,
    Type(TypeId),
    Variant(&'a Variant),
    /// The parent has no members. Every key is unknown.
    Nothing,
}

/// Where the walk is: the product of the enclosing windows, the depth, and
/// the response path so far.
#[derive(Clone, Copy)]
struct At<'p> {
    window: u64,
    depth: u32,
    path: &'p str,
}

/// How a selection names a variant of a data enum.
#[derive(Clone, Copy)]
enum Via {
    /// `$on: { variant: ... }`. The key is the variant.
    On,
    /// `variant: ...` next to no `$on`. The key may alias the variant with `$field`.
    Path,
}

impl<'a> Walk<'a> {
    fn members(
        &mut self,
        scope: Scope<'a>,
        fields: &[Selected],
        at: At<'_>,
    ) -> Result<Vec<Planned>, Error> {
        if at.depth > self.schema.limits().selection_depth {
            return Err(Error::envelope(
                ErrorCode::BadSelection,
                "selection is too deep",
            ));
        }
        fields
            .iter()
            .map(|selected| self.member(scope, selected, at))
            .collect()
    }

    fn member(
        &mut self,
        scope: Scope<'a>,
        selected: &Selected,
        at: At<'_>,
    ) -> Result<Planned, Error> {
        self.count()?;
        let here = join(at.path, selected.key());
        let asked = match selected.body() {
            Body::Asked(asked) => asked,
            Body::Refused(reason) => {
                self.cost = self.cost.saturating_add(at.window);
                return Ok(self.refuse(selected.key(), here, Refused::selection(reason)));
            }
        };
        let name = selected.schema_name();
        let schema = self.schema;
        let found = match scope {
            Scope::Root => schema.root_method(name),
            Scope::Type(id) => schema.field(id, name),
            Scope::Variant(variant) => variant.fields().iter().find(|field| field.name() == name),
            Scope::Nothing => None,
        };
        let Some(field) = found else {
            let message = if matches!(scope, Scope::Variant(_)) {
                "unknown variant field"
            } else {
                "unknown field"
            };
            return Ok(self.refuse(selected.key(), here, Refused::selection(message)));
        };
        if field.is_mutate() {
            self.mutate = true;
        }
        let mut problems = Vec::new();
        let args = self.arguments(field, asked, &mut problems);
        let list = self.list(field, asked, &mut problems);
        let own = list.map_or(1, |(window, _)| window.limit());
        let inner = At {
            window: at.window.saturating_mul(own),
            depth: at.depth,
            path: &here,
        };
        // The member itself is called once per element of the enclosing
        // windows, also when its own window is empty.
        self.cost = self
            .cost
            .saturating_add(at.window.saturating_mul(own.max(1)));
        // The slot failures of this node come before those of its children.
        let mark = self.slots.len();
        let shape = self.shape(field, asked, inner)?;
        let node = match (problems.first(), shape) {
            (first, Err(reason)) => {
                let node = plan::Node::Refused(first.unwrap_or(&reason).clone());
                problems.push(reason);
                node
            }
            (Some(first), Ok(_)) => plan::Node::Refused(first.clone()),
            (None, Ok(shape)) => plan::Node::Field(Box::new(plan::Field {
                declared: field.clone(),
                args,
                write: field
                    .is_mutate()
                    .then(|| plan::Write::new(here.clone(), asked.args())),
                select: match list {
                    Some((window, bound)) => Select::List {
                        window,
                        bound,
                        each: shape,
                    },
                    None => Select::One(shape),
                },
            })),
        };
        self.slots.splice(
            mark..mark,
            problems.into_iter().map(|refused| Refusal {
                path: here.clone(),
                refused,
            }),
        );
        Ok(Planned {
            key: selected.key().to_owned(),
            node,
        })
    }

    /// The arguments with defaults filled in.
    fn arguments(&self, field: &Field, asked: &Asked, problems: &mut Vec<Refused>) -> Args {
        let given = asked.args();
        if !field.is_method() && !given.is_empty() {
            problems.push(Refused::selection("$args is not valid on a field"));
            return Vec::new();
        }
        let declared = |name: &str| field.args().iter().find(|arg| arg.name().as_str() == name);
        for (name, _) in given {
            if declared(name).is_none() {
                problems.push(Refused::selection(format!("unknown argument `{name}`")));
            }
        }
        for arg in field.args() {
            if arg.is_required() && !given.iter().any(|(name, _)| name == arg.name().as_str()) {
                problems.push(Refused::selection(format!(
                    "missing argument `{}`",
                    arg.name()
                )));
            }
        }
        for (name, value) in given {
            if let Some(arg) = declared(name) {
                if !Checker::new(self.schema).ty_matches(arg.ty(), value) {
                    // The call is well formed. Its value is not one the schema accepts.
                    problems.push(Refused::request(format!(
                        "argument `{name}` has the wrong type"
                    )));
                }
            }
        }
        let mut args = given.to_vec();
        for arg in field.args() {
            let Some(default) = arg.default() else {
                continue;
            };
            if !given.iter().any(|(name, _)| name == arg.name().as_str()) {
                args.push((arg.name().to_string(), default.into()));
            }
        }
        args
    }
}

impl Checker<'_> {
    /// The same value rules apply to arguments and to an object's identity.
    pub(crate) fn ty_matches(&self, ty: &ResolvedType, value: &Value) -> bool {
        if matches!(value, Value::Null) {
            return ty.is_optional();
        }
        let Some(bound) = ty.list_bound() else {
            return self.id_matches(ty.id(), value);
        };
        let Value::Array(items) = value else {
            return false;
        };
        bound.admits(items.len()) && items.iter().all(|item| self.id_matches(ty.id(), item))
    }

    fn id_matches(&self, id: TypeId, value: &Value) -> bool {
        if let Some(builtin) = self.schema.builtin(id) {
            return value.is(builtin);
        }
        match self.schema.get(id) {
            Some(TypeDef::Enum { variants, .. }) => self.enum_matches(variants, value),
            Some(TypeDef::Struct { fields, .. }) => self.fields_match(fields, value),
            _ => false,
        }
    }

    fn enum_matches(&self, variants: &[Variant], value: &Value) -> bool {
        let data = variants.iter().any(|variant| !variant.fields().is_empty());
        if !data {
            let Value::Text(text) = value else {
                return false;
            };
            return variants
                .iter()
                .any(|variant| variant.name().as_str() == text);
        }
        let Value::Map(entries) = value else {
            return false;
        };
        let [(name, body)] = entries.as_slice() else {
            return false;
        };
        let Some(variant) = variants
            .iter()
            .find(|variant| variant.name().as_str() == name)
        else {
            return false;
        };
        if variant.fields().is_empty() {
            return matches!(body, Value::Null);
        }
        self.fields_match(variant.fields(), body)
    }

    fn fields_match(&self, fields: &[Field], value: &Value) -> bool {
        let Value::Map(entries) = value else {
            return false;
        };
        if entries
            .iter()
            .any(|(key, _)| fields.iter().all(|field| field.name().as_str() != key))
        {
            return false;
        }
        fields.iter().all(|field| {
            match entries.iter().find(|(key, _)| key == field.name().as_str()) {
                None => field.ty().is_optional(),
                Some((_, value)) => self.ty_matches(field.ty(), value),
            }
        })
    }
}

impl<'a> Walk<'a> {
    /// The window of a list member, with the bound its schema type declares.
    /// `None` for a member that is not a list, and for a window that is refused.
    fn list(
        &self,
        field: &Field,
        asked: &Asked,
        problems: &mut Vec<Refused>,
    ) -> Option<(Window, Bound)> {
        let Some(bound) = field.ty().list_bound() else {
            if asked.part().is_some() {
                problems.push(Refused::selection("index operator on a non-list"));
            }
            return None;
        };
        let slice_max = u64::from(self.schema.limits().slice_max);
        let window = match (asked.part(), bound) {
            (Some(Part::Slice(slice)), _) if slice.len() > slice_max => {
                problems.push(Refused::selection("slice is longer than the maximum"));
                return None;
            }
            (Some(part), _) => Window::from(part),
            (None, Bound::AtMost(bound)) => Window::All { bound },
            (None, Bound::Unbounded) => {
                problems.push(Refused::selection("unbounded list"));
                return None;
            }
        };
        Some((window, bound))
    }

    /// What is selected beneath a node. `at` is the node itself.
    fn shape(
        &mut self,
        field: &'a Field,
        asked: &Asked,
        at: At<'_>,
    ) -> Result<Result<Shape, Refused>, Error> {
        let schema = self.schema;
        let id = field.ty().id();
        let deeper = At {
            depth: at.depth + 1,
            ..at
        };
        let def = schema.get(id);
        let variants = def
            .and_then(TypeDef::variants)
            .filter(|_| schema.is_data_enum(id));
        Ok(match (asked.node(), def, variants) {
            (Node::On(_), _, _) if field.ty().is_list() => {
                Err(Refused::selection("$on is not legal on a list"))
            }
            (Node::On(selected), _, Some(variants)) => {
                let mut branches = Vec::with_capacity(selected.len());
                for branch in selected {
                    branches.push(self.branch(variants, branch, Via::On, at)?);
                }
                Ok(Shape::Enum(Variants::On(branches)))
            }
            (Node::On(_), _, None) => Err(Refused::selection("$on is only valid on a data enum")),
            // Path access: each key names a variant.
            (Node::Fields(children), _, Some(variants)) => {
                let mut branches = Vec::with_capacity(children.len());
                for child in children {
                    branches.push(self.branch(variants, child, Via::Path, at)?);
                }
                Ok(Shape::Enum(Variants::Paths(branches)))
            }
            (Node::Fields(children), Some(TypeDef::Object { name, .. }), _) => Ok(Shape::Object {
                id,
                name: name.clone(),
                fields: self.members(Scope::Type(id), children, deeper)?,
            }),
            (Node::Fields(children), Some(TypeDef::Struct { .. }), _) => Ok(Shape::Fields(
                self.members(Scope::Type(id), children, deeper)?,
            )),
            (Node::Fields(children), _, _) => {
                self.members(Scope::Nothing, children, deeper)?;
                Err(Refused::selection(
                    "only objects, structs, and data enums take fields",
                ))
            }
            (Node::Leaf, Some(TypeDef::Object { .. }), _) => {
                Err(Refused::selection("object selections must name fields"))
            }
            (Node::Leaf, Some(TypeDef::Struct { .. }), _) => Ok(Shape::WholeStruct(id)),
            (Node::Leaf, Some(TypeDef::Enum { .. }), _) => Ok(Shape::Enum(Variants::Tag)),
            (Node::Leaf, Some(TypeDef::Scalar { .. }) | None, _) => schema
                .builtin(id)
                .map(Shape::Scalar)
                .ok_or_else(|| Refused::selection("unknown type")),
        })
    }

    /// One variant of a data enum. `$on` and path access are checked the same way.
    /// `at` is the enum node.
    fn branch(
        &mut self,
        variants: &'a [Variant],
        selected: &Selected,
        via: Via,
        at: At<'_>,
    ) -> Result<Branch, Error> {
        self.count()?;
        let key = selected.key();
        let path = join(at.path, key);
        let variant = match via {
            Via::On => key,
            Via::Path => selected.schema_name().as_str(),
        };
        let found = variants.iter().find(|item| item.name().as_str() == variant);
        let body = match (selected.body(), found) {
            (Body::Refused(reason), _) => BranchBody::Refused(Refused::selection(reason)),
            (Body::Asked(_), None) => BranchBody::Refused(Refused::selection("unknown variant")),
            (Body::Asked(asked), Some(found)) => {
                let operators = !asked.args().is_empty()
                    || asked.part().is_some()
                    || (matches!(via, Via::On) && asked.target().is_some());
                match asked.node() {
                    Node::Leaf if !operators => BranchBody::Tag,
                    Node::Fields(_) if !operators && found.fields().is_empty() => {
                        BranchBody::Refused(Refused::selection("unit variant has no fields"))
                    }
                    Node::Fields(children) if !operators => {
                        let inside = At { path: &path, ..at };
                        BranchBody::Fields(self.members(Scope::Variant(found), children, inside)?)
                    }
                    Node::Leaf | Node::Fields(_) | Node::On(_) => BranchBody::Refused(
                        Refused::selection("operators are not legal on a variant"),
                    ),
                }
            }
        };
        if let BranchBody::Refused(refused) = &body {
            self.slots.push(Refusal {
                path,
                refused: refused.clone(),
            });
        }
        Ok(Branch {
            key: key.to_owned(),
            variant: variant.to_owned(),
            body,
        })
    }

    fn count(&mut self) -> Result<(), Error> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > self.schema.limits().selection_nodes {
            return Err(Error::envelope(
                ErrorCode::BadSelection,
                "selection has too many nodes",
            ));
        }
        Ok(())
    }

    fn refuse(&mut self, key: &str, path: String, refused: Refused) -> Planned {
        self.slots.push(Refusal {
            path,
            refused: refused.clone(),
        });
        Planned {
            key: key.to_owned(),
            node: plan::Node::Refused(refused),
        }
    }
}

fn join(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_owned()
    } else {
        format!("{parent}.{key}")
    }
}
