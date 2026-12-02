//! The schema plane over the wire (SPEC-02 §8, §12.33; T-409): `SCHEMA_TXN`
//! and `SCHEMA_PLAN` carry `ops`, a list of entries — one a `SchemaOp`.
//!
//! An op entry is a TLV map: `kind` (the op registry's number, SPEC-01 §16,
//! in registry order) and the op's fields. Field numbers have ONE meaning
//! each, whatever op they sit on (§12.23: "an SDK holds one enum"): a model
//! key is `model_key` in `AddState`, in `AddTransition` and in
//! `CreateNodeType` alike. The write side mirrors the read side (§12.32 f):
//! an attribute's type is the string `read::type_name` writes, a role's
//! scopes and every token are the names the catalog's tables carry, a
//! grant's target is the `GRANT` frame's form. Lists are `[u32 count]` then
//! `[u32 len][bytes]` an item; values cross with the one inline value codec.
//!
//! `SCHEMA_PLAN` is answered by an ACK carrying, per op, whether the catalog
//! would take it — and for a refusal the R13 rule and the live-reference
//! path — beside the schema epoch, unchanged. `SCHEMA_TXN` is answered by
//! an ACK carrying the new schema epoch, or the first refusal's error.

use crate::commands::{CommandError, codes};
use crate::tlv::{TlvMap, decode_list, encode_list};
use crate::value;
use lattice_core::value::Value;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::{OpResult, SchemaOp};
use std::fmt;

/// The envelope: what frames and entries are made of.
pub mod schema_tags {
    /// `list<entry>` — SCHEMA_TXN and SCHEMA_PLAN: the ops, in order.
    pub const OPS: u16 = 0x0120;
    /// `u16` — an op entry: the kind, in registry order.
    pub const KIND: u16 = 0x0121;
    /// `list<entry>` — SCHEMA_PLAN's ACK: one a op, in order.
    pub const RESULTS: u16 = 0x0122;
    /// `u64` — SCHEMA_PLAN's ACK (the epoch, unchanged) and SCHEMA_TXN's
    /// (the new one).
    pub const SCHEMA_EPOCH: u16 = 0x0123;
    /// `u32` — a result entry: which op, by its place in `ops`.
    pub const OP_INDEX: u16 = 0x0124;
    /// `u8` — a result entry: 1 the catalog takes the op, 0 it does not.
    pub const ACCEPTED: u16 = 0x0125;
    /// `string` — a result entry: why not.
    pub const ERROR: u16 = 0x0126;
    /// `string` — a result entry: the R13 rule that refused.
    pub const RULE: u16 = 0x0127;
    /// `string` — a result entry: the live reference that refused.
    pub const PATH: u16 = 0x0128;
}

/// The op kinds, in registry order (SPEC-01 §16).
pub mod op_kinds {
    pub const CREATE_GRAPH: u16 = 0;
    pub const DROP_GRAPH: u16 = 1;
    pub const CREATE_ENUM: u16 = 2;
    pub const ADD_ENUM_VALUE: u16 = 3;
    pub const DEPRECATE_ENUM_VALUE: u16 = 4;
    pub const REMOVE_ENUM_VALUE: u16 = 5;
    pub const CREATE_RECORD: u16 = 6;
    pub const ADD_RECORD_FIELD: u16 = 7;
    pub const REMOVE_RECORD_FIELD: u16 = 8;
    pub const CREATE_KEY_TYPE: u16 = 9;
    pub const CREATE_ATTRIBUTE: u16 = 10;
    pub const ALTER_ATTRIBUTE_CODEC: u16 = 11;
    pub const CREATE_ATTRIBUTE_SET: u16 = 12;
    pub const CREATE_STATE_MODEL: u16 = 13;
    pub const ADD_STATE: u16 = 14;
    pub const ADD_TRANSITION: u16 = 15;
    pub const ALTER_TRANSITION_TIMING: u16 = 16;
    pub const DEPRECATE_STATE: u16 = 17;
    pub const REMOVE_STATE: u16 = 18;
    pub const CREATE_NODE_TYPE: u16 = 19;
    pub const DEPRECATE_NODE_TYPE: u16 = 20;
    pub const CREATE_INDEX: u16 = 21;
    pub const DROP_INDEX: u16 = 22;
    pub const CREATE_RULE: u16 = 23;
    pub const REMOVE_RULE: u16 = 24;
    pub const CREATE_ROLE: u16 = 25;
    pub const GRANT: u16 = 26;
    pub const REVOKE: u16 = 27;
    pub const DEPRECATE_ATTRIBUTE: u16 = 28;
    pub const REMOVE_ATTRIBUTE: u16 = 29;
    pub const ALTER_NODE_TYPE: u16 = 30;

    /// How many kinds the registry holds.
    pub const COUNT: u16 = 31;

    /// The kind's name, as the catalog's tables would spell it.
    pub fn name(kind: u16) -> Option<&'static str> {
        Some(match kind {
            CREATE_GRAPH => "create_graph",
            DROP_GRAPH => "drop_graph",
            CREATE_ENUM => "create_enum",
            ADD_ENUM_VALUE => "add_enum_value",
            DEPRECATE_ENUM_VALUE => "deprecate_enum_value",
            REMOVE_ENUM_VALUE => "remove_enum_value",
            CREATE_RECORD => "create_record",
            ADD_RECORD_FIELD => "add_record_field",
            REMOVE_RECORD_FIELD => "remove_record_field",
            CREATE_KEY_TYPE => "create_key_type",
            CREATE_ATTRIBUTE => "create_attribute",
            ALTER_ATTRIBUTE_CODEC => "alter_attribute_codec",
            CREATE_ATTRIBUTE_SET => "create_attribute_set",
            CREATE_STATE_MODEL => "create_state_model",
            ADD_STATE => "add_state",
            ADD_TRANSITION => "add_transition",
            ALTER_TRANSITION_TIMING => "alter_transition_timing",
            DEPRECATE_STATE => "deprecate_state",
            REMOVE_STATE => "remove_state",
            CREATE_NODE_TYPE => "create_node_type",
            DEPRECATE_NODE_TYPE => "deprecate_node_type",
            CREATE_INDEX => "create_index",
            DROP_INDEX => "drop_index",
            CREATE_RULE => "create_rule",
            REMOVE_RULE => "remove_rule",
            CREATE_ROLE => "create_role",
            GRANT => "grant",
            REVOKE => "revoke",
            DEPRECATE_ATTRIBUTE => "deprecate_attribute",
            REMOVE_ATTRIBUTE => "remove_attribute",
            ALTER_NODE_TYPE => "alter_node_type",
            _ => return None,
        })
    }

    /// Every kind's name, in registry order — the hint for an unknown one.
    pub fn names() -> Vec<&'static str> {
        (0..COUNT).filter_map(name).collect()
    }
}

/// An op's fields: one meaning a number, whatever op it sits on.
pub mod op_fields {
    /// `string` — the entity the op names (a graph, an enum, an attribute,
    /// a model, a transition, a node type, an index, a rule, a role, a set,
    /// a key type, a record: its key).
    pub const KEY: u16 = 0x0200;
    /// `string` — a display name.
    pub const DISPLAY_NAME: u16 = 0x0201;
    /// `i64` — a graph's creation time, microseconds.
    pub const CREATED_AT_US: u16 = 0x0202;
    /// `list<string>` — an enum type's values, in declaration order.
    pub const VALUES: u16 = 0x0203;
    /// `string` — the enum type an op names.
    pub const ENUM_KEY: u16 = 0x0204;
    /// `string` — the enum value an op names.
    pub const VALUE_KEY: u16 = 0x0205;
    /// `list<entry {name, type}>` — a record type's fields, in order.
    pub const FIELDS: u16 = 0x0206;
    /// `string` — a field's name; a rule's record field.
    pub const NAME: u16 = 0x0207;
    /// `string` — a type, as `read::type_name` / `read::elem_name` writes it.
    pub const TYPE: u16 = 0x0208;
    /// `string` — the record type an op names.
    pub const RECORD_KEY: u16 = 0x0209;
    /// `string` — the field an op removes.
    pub const FIELD: u16 = 0x020A;
    /// `u8` — a key type's density: 0 dense, 1 sparse.
    pub const DENSITY: u16 = 0x020B;
    /// `u8` — a key type's axis: 0 ordinal, 1 temporal.
    pub const AXIS: u16 = 0x020C;
    /// `u8` — an attribute's `required`: 0 or 1.
    pub const REQUIRED: u16 = 0x020D;
    /// An inline value — an attribute's default.
    pub const DEFAULT: u16 = 0x020E;
    /// `string` — an attribute's codec override.
    pub const CODEC: u16 = 0x020F;
    /// `u8` — an attribute's monotonicity: 0 none, 1 increasing, 2 decreasing.
    pub const MONOTONICITY: u16 = 0x0210;
    /// `string` — the extra scope a write needs (an attribute's, a set's).
    pub const WRITE_SCOPE: u16 = 0x0211;
    /// `u8` — a set's kind: 0 scalar, 1 table.
    pub const SET_KIND: u16 = 0x0212;
    /// `list<string>` — a set's members, in order.
    pub const MEMBERS: u16 = 0x0213;
    /// `u8` — a state model's class: 0 finalizing, 1 endless.
    pub const CLASS: u16 = 0x0214;
    /// `string` — a state model's initial state.
    pub const INITIAL: u16 = 0x0215;
    /// `list<entry {key, state_name, success_terminal, failure_terminal}>` —
    /// a state model's states, in order.
    pub const STATES: u16 = 0x0216;
    /// `string` — the state an op names.
    pub const STATE_KEY: u16 = 0x0217;
    /// `entry {key, state_name, success_terminal, failure_terminal}` — the
    /// state an op adds.
    pub const STATE: u16 = 0x0218;
    /// `u8` — a state's success terminal flag: 0 or 1.
    pub const SUCCESS_TERMINAL: u16 = 0x0219;
    /// `u8` — a state's failure terminal flag: 0 or 1.
    pub const FAILURE_TERMINAL: u16 = 0x021A;
    /// `string` — the state model an op names.
    pub const MODEL_KEY: u16 = 0x021B;
    /// `string` — a transition's source state.
    pub const FROM: u16 = 0x021C;
    /// `string` — a transition's target state.
    pub const TO: u16 = 0x021D;
    /// `list<string>` — a transition's requirement rules, in order.
    pub const REQUIREMENTS: u16 = 0x021E;
    /// `list<string>` — a transition's actor classes (`human`, `agent`,
    /// `system`, `timer`, `guard`), in order.
    pub const ACTORS: u16 = 0x021F;
    /// `string` — a transition's payload record type.
    pub const PAYLOAD_TYPE: u16 = 0x0220;
    /// `entry {lag_ms?, deadline_ms?, on_deadline?}` — a transition's timing.
    pub const TIMING: u16 = 0x0221;
    /// `list<entry {effect, instance_of?}>` — a transition's effects, in order.
    pub const EFFECTS: u16 = 0x0222;
    /// `string` — the transition an op names.
    pub const TRANSITION_KEY: u16 = 0x0223;
    /// `u64` — a transition's lag, milliseconds.
    pub const LAG_MS: u16 = 0x0224;
    /// `u64` — a transition's deadline, milliseconds.
    pub const DEADLINE_MS: u16 = 0x0225;
    /// `string` — the transition a deadline fires.
    pub const ON_DEADLINE: u16 = 0x0226;
    /// `string` — an effect's name: `spawn`, `select_branch`, `cancel_siblings`.
    pub const EFFECT: u16 = 0x0227;
    /// `string` — what `spawn` instantiates.
    pub const INSTANCE_OF: u16 = 0x0228;
    /// `string` — the node type an op names.
    pub const TYPE_KEY: u16 = 0x0229;
    /// `string` — a node type's parent type.
    pub const PARENT_TYPE: u16 = 0x022A;
    /// `string` — a node type's state model.
    pub const STATE_MODEL: u16 = 0x022B;
    /// `string` — a node type's key type.
    pub const KEY_TYPE: u16 = 0x022C;
    /// `list<string>` — a node type's attribute sets, in order.
    pub const ATTRIBUTE_SETS: u16 = 0x022D;
    /// `list<entry {lock_state, writable_sets}>` — a node type's state locks.
    pub const STATE_LOCKS: u16 = 0x022E;
    /// `list<string>` — the sets a state lock leaves writable, in order.
    pub const WRITABLE_SETS: u16 = 0x022F;
    /// `string` — the state a state lock is on.
    pub const LOCK_STATE: u16 = 0x0230;
    /// `u8` — an index's kind: 0 by_state, 1 attr_presence, 2 set_presence.
    pub const INDEX_KIND: u16 = 0x0231;
    /// `string` — what an index is declared on: a node type, an attribute, a set.
    pub const ON: u16 = 0x0232;
    /// `u16` — a rule's predicate form, in declaration order.
    pub const FORM: u16 = 0x0233;
    /// `string` — the attribute a rule reads.
    pub const ATTR: u16 = 0x0234;
    /// `string` — a rule's comparison: `eq`, `ne`, `gt`, `gte`, `lt`, `lte`.
    pub const OP: u16 = 0x0235;
    /// An inline value — a rule's value.
    pub const VALUE: u16 = 0x0236;
    /// `u64` — `cell_count_gte`'s count.
    pub const K: u16 = 0x0237;
    /// `u64` — `cell_field_count_gte`'s minimum.
    pub const MIN: u16 = 0x0238;
    /// `i64` — `epoch_gte`'s age, microseconds.
    pub const AGE_US: u16 = 0x0239;
    /// `u8` — `children_state`'s success flag: 0 or 1.
    pub const SUCCESS: u16 = 0x023A;
    /// `u8` — `children_state`'s "every child" flag: 0 or 1.
    pub const EXPECT_ALL: u16 = 0x023B;
    /// `list<inline value>` — `set_member`'s values.
    pub const SET: u16 = 0x023C;
    /// `string` — `str_eq`'s and `str_prefix`'s text.
    pub const TEXT: u16 = 0x023D;
    /// `string` — the role a grant or a revocation names.
    pub const ROLE: u16 = 0x023E;
    /// `string` — a grant's subject.
    pub const SUBJECT: u16 = 0x023F;
    /// `string` — a grant's target: `database`, `graph:<key>`, `node:<id>`.
    pub const TARGET: u16 = 0x0240;
    /// `list<string>` — the sets `alter_node_type` adds.
    pub const ADD_SETS: u16 = 0x0241;
    /// `list<string>` — the sets `alter_node_type` removes.
    pub const REMOVE_SETS: u16 = 0x0242;
    /// `list<string>` — a role's scopes, in order.
    pub const SCOPES: u16 = 0x0243;
    /// `string` — a state's display name.
    pub const STATE_NAME: u16 = 0x0244;
}

fn invalid(hint: String, detail: String) -> CommandError {
    CommandError {
        code: codes::INVALID_KEY,
        hint,
        detail,
    }
}

fn field_name(tag: u16) -> String {
    let all = [
        (op_fields::KEY, "key"),
        (op_fields::DISPLAY_NAME, "display_name"),
        (op_fields::CREATED_AT_US, "created_at_us"),
        (op_fields::VALUES, "values"),
        (op_fields::ENUM_KEY, "enum_key"),
        (op_fields::VALUE_KEY, "value_key"),
        (op_fields::FIELDS, "fields"),
        (op_fields::NAME, "name"),
        (op_fields::TYPE, "type"),
        (op_fields::RECORD_KEY, "record_key"),
        (op_fields::FIELD, "field"),
        (op_fields::DENSITY, "density"),
        (op_fields::AXIS, "axis"),
        (op_fields::REQUIRED, "required"),
        (op_fields::DEFAULT, "default"),
        (op_fields::CODEC, "codec"),
        (op_fields::MONOTONICITY, "monotonicity"),
        (op_fields::WRITE_SCOPE, "write_scope"),
        (op_fields::SET_KIND, "set_kind"),
        (op_fields::MEMBERS, "members"),
        (op_fields::CLASS, "class"),
        (op_fields::INITIAL, "initial"),
        (op_fields::STATES, "states"),
        (op_fields::STATE_KEY, "state_key"),
        (op_fields::STATE, "state"),
        (op_fields::SUCCESS_TERMINAL, "success_terminal"),
        (op_fields::FAILURE_TERMINAL, "failure_terminal"),
        (op_fields::MODEL_KEY, "model_key"),
        (op_fields::FROM, "from"),
        (op_fields::TO, "to"),
        (op_fields::REQUIREMENTS, "requirements"),
        (op_fields::ACTORS, "actors"),
        (op_fields::PAYLOAD_TYPE, "payload_type"),
        (op_fields::TIMING, "timing"),
        (op_fields::EFFECTS, "effects"),
        (op_fields::TRANSITION_KEY, "transition_key"),
        (op_fields::LAG_MS, "lag_ms"),
        (op_fields::DEADLINE_MS, "deadline_ms"),
        (op_fields::ON_DEADLINE, "on_deadline"),
        (op_fields::EFFECT, "effect"),
        (op_fields::INSTANCE_OF, "instance_of"),
        (op_fields::TYPE_KEY, "type_key"),
        (op_fields::PARENT_TYPE, "parent_type"),
        (op_fields::STATE_MODEL, "state_model"),
        (op_fields::KEY_TYPE, "key_type"),
        (op_fields::ATTRIBUTE_SETS, "attribute_sets"),
        (op_fields::STATE_LOCKS, "state_locks"),
        (op_fields::WRITABLE_SETS, "writable_sets"),
        (op_fields::LOCK_STATE, "lock_state"),
        (op_fields::INDEX_KIND, "index_kind"),
        (op_fields::ON, "on"),
        (op_fields::FORM, "form"),
        (op_fields::ATTR, "attr"),
        (op_fields::OP, "op"),
        (op_fields::VALUE, "value"),
        (op_fields::K, "k"),
        (op_fields::MIN, "min"),
        (op_fields::AGE_US, "age_us"),
        (op_fields::SUCCESS, "success"),
        (op_fields::EXPECT_ALL, "expect_all"),
        (op_fields::SET, "set"),
        (op_fields::TEXT, "text"),
        (op_fields::ROLE, "role"),
        (op_fields::SUBJECT, "subject"),
        (op_fields::TARGET, "target"),
        (op_fields::ADD_SETS, "add_sets"),
        (op_fields::REMOVE_SETS, "remove_sets"),
        (op_fields::SCOPES, "scopes"),
        (op_fields::STATE_NAME, "state_name"),
    ];
    all.iter()
        .find(|(tag_, _)| *tag_ == tag)
        .map_or_else(|| format!("{tag:#06x}"), |(_, name)| name.to_string())
}

/// What an op's fields are read as: every read names its field.
struct Fields<'a> {
    t: &'a TlvMap,
    /// The op's name, for the refusals.
    op: &'static str,
}

impl<'a> Fields<'a> {
    fn bad(&self, tag: u16, what: &str) -> CommandError {
        invalid(
            format!("{}: {}", self.op, field_name(tag)),
            format!("{what} (tag {:#06x})", tag as usize),
        )
    }

    fn key(&self, tag: u16) -> Result<Key, CommandError> {
        self.opt_key(tag)?
            .ok_or_else(|| self.bad(tag, "is required"))
    }

    fn opt_key(&self, tag: u16) -> Result<Option<Key>, CommandError> {
        match self.t.get(tag) {
            None => Ok(None),
            Some(bytes) => {
                let text = std::str::from_utf8(bytes).map_err(|_| self.bad(tag, "is not utf8"))?;
                Key::parse(text)
                    .map_err(|e| self.bad(tag, &format!("{text:?} is not a key: {e}")))
                    .map(Some)
            }
        }
    }

    fn text(&self, tag: u16) -> Result<String, CommandError> {
        self.opt_text(tag)?
            .ok_or_else(|| self.bad(tag, "is required"))
    }

    fn opt_text(&self, tag: u16) -> Result<Option<String>, CommandError> {
        self.t
            .get(tag)
            .map(|bytes| {
                std::str::from_utf8(bytes)
                    .map(|s| s.to_string())
                    .map_err(|_| self.bad(tag, "is not utf8"))
            })
            .transpose()
    }

    /// A `u8` the listed tokens name; the hint lists them.
    fn choice(&self, tag: u16, names: &[&str]) -> Result<u8, CommandError> {
        let text = self.text(tag)?;
        names
            .iter()
            .position(|n| *n == text)
            .map(|i| i as u8)
            .ok_or_else(|| {
                invalid(
                    format!("{}: {}: {}", self.op, field_name(tag), names.join(" | ")),
                    format!("{text:?} is not one of them"),
                )
            })
    }

    fn boolean(&self, tag: u16) -> Result<bool, CommandError> {
        let text = self.text(tag)?;
        match text.as_str() {
            "true" | "1" => Ok(true),
            "false" | "0" => Ok(false),
            _ => Err(self.bad(tag, "is true or false")),
        }
    }

    fn u64(&self, tag: u16) -> Result<u64, CommandError> {
        self.opt_u64(tag)?
            .ok_or_else(|| self.bad(tag, "is required"))
    }

    fn opt_u64(&self, tag: u16) -> Result<Option<u64>, CommandError> {
        match self.t.get(tag) {
            None => Ok(None),
            Some(bytes) => <[u8; 8]>::try_from(bytes)
                .map(|b| Some(u64::from_le_bytes(b)))
                .map_err(|_| self.bad(tag, "is 8 bytes, little-endian")),
        }
    }

    fn i64(&self, tag: u16) -> Result<i64, CommandError> {
        let bytes = self
            .t
            .get(tag)
            .ok_or_else(|| self.bad(tag, "is required"))?;
        <[u8; 8]>::try_from(bytes)
            .map(i64::from_le_bytes)
            .map_err(|_| self.bad(tag, "is 8 bytes, little-endian"))
    }

    fn inline(&self, tag: u16) -> Result<Value, CommandError> {
        self.opt_inline(tag)?
            .ok_or_else(|| self.bad(tag, "is required"))
    }

    fn opt_inline(&self, tag: u16) -> Result<Option<Value>, CommandError> {
        self.t
            .get(tag)
            .map(|bytes| value::decode_inline(bytes).map_err(|e| self.bad(tag, &e.to_string())))
            .transpose()
    }

    fn texts(&self, tag: u16) -> Result<Vec<String>, CommandError> {
        self.opt_texts(tag)?
            .ok_or_else(|| self.bad(tag, "is required"))
    }

    fn opt_texts(&self, tag: u16) -> Result<Option<Vec<String>>, CommandError> {
        self.t
            .get(tag)
            .map(|bytes| {
                decode_list(bytes)
                    .map_err(|e| self.bad(tag, &format!("is a list: {e}")))?
                    .into_iter()
                    .map(|item| {
                        std::str::from_utf8(item)
                            .map(|s| s.to_string())
                            .map_err(|_| self.bad(tag, "holds a string that is not utf8"))
                    })
                    .collect()
            })
            .transpose()
    }

    fn inlines(&self, tag: u16) -> Result<Vec<Value>, CommandError> {
        decode_list(
            self.t
                .get(tag)
                .ok_or_else(|| self.bad(tag, "is required"))?,
        )
        .map_err(|e| self.bad(tag, &format!("is a list: {e}")))?
        .iter()
        .map(|item| value::decode_inline(item).map_err(|e| self.bad(tag, &e.to_string())))
        .collect()
    }

    fn entry(&self, tag: u16) -> Result<TlvMap, CommandError> {
        self.opt_entry(tag)?
            .ok_or_else(|| self.bad(tag, "is required"))
    }

    fn opt_entry(&self, tag: u16) -> Result<Option<TlvMap>, CommandError> {
        self.t
            .get(tag)
            .map(|bytes| {
                TlvMap::decode(bytes).map_err(|e| self.bad(tag, &format!("is a TLV entry: {e}")))
            })
            .transpose()
    }

    fn entries(&self, tag: u16) -> Result<Vec<TlvMap>, CommandError> {
        Ok(self.opt_entries(tag)?.unwrap_or_default())
    }

    fn opt_entries(&self, tag: u16) -> Result<Option<Vec<TlvMap>>, CommandError> {
        self.t
            .get(tag)
            .map(|bytes| {
                decode_list(bytes)
                    .map_err(|e| self.bad(tag, &format!("is a list: {e}")))?
                    .iter()
                    .map(|item| {
                        TlvMap::decode(item).map_err(|e| {
                            self.bad(tag, &format!("holds an entry that is not a TLV: {e}"))
                        })
                    })
                    .collect()
            })
            .transpose()
    }

    /// A type string, as `read::type_name` writes it.
    fn attr_type(&self, tag: u16) -> Result<AttrType, CommandError> {
        let text = self.text(tag)?;
        lattice_tx::read::parse_attr_type(&text)
            .ok_or_else(|| self.bad(tag, &format!("{text:?} is not a type")))
    }

    fn elem_type(&self, tag: u16) -> Result<ElemType, CommandError> {
        let text = self.text(tag)?;
        lattice_tx::read::parse_elem_name(&text)
            .ok_or_else(|| self.bad(tag, &format!("{text:?} is not a type")))
    }

    /// Every field the op's kind does not read is a refusal: nothing is
    /// ignored, so a misspelling never passes as configuration.
    fn only(&self, read: &[u16]) -> Result<(), CommandError> {
        for tag in self.t.keys() {
            if tag != schema_tags::KIND && !read.contains(&tag) {
                return Err(invalid(
                    format!("{}: {} is not a field of it", self.op, field_name(tag)),
                    format!("tag {tag:#06x}"),
                ));
            }
        }
        Ok(())
    }
}

fn state_of(fields: &Fields<'_>) -> Result<State, CommandError> {
    Ok(State {
        key: fields.key(op_fields::KEY)?,
        name: fields.text(op_fields::STATE_NAME)?,
        success_terminal: fields.boolean(op_fields::SUCCESS_TERMINAL)?,
        failure_terminal: fields.boolean(op_fields::FAILURE_TERMINAL)?,
    })
}

fn encode_state(state: &State) -> Vec<u8> {
    let mut t = TlvMap::new();
    t.put_str(op_fields::KEY, state.key.as_str());
    t.put_str(op_fields::STATE_NAME, &state.name);
    t.put_str(
        op_fields::SUCCESS_TERMINAL,
        if state.success_terminal {
            "true"
        } else {
            "false"
        },
    );
    t.put_str(
        op_fields::FAILURE_TERMINAL,
        if state.failure_terminal {
            "true"
        } else {
            "false"
        },
    );
    t.encode()
}

fn timing_of(fields: &Fields<'_>) -> Result<TransitionTiming, CommandError> {
    let timing = Fields {
        t: &fields.entry(op_fields::TIMING)?,
        op: "timing",
    };
    timing.only(&[
        op_fields::LAG_MS,
        op_fields::DEADLINE_MS,
        op_fields::ON_DEADLINE,
    ])?;
    Ok(TransitionTiming {
        lag_ms: timing.opt_u64(op_fields::LAG_MS)?,
        deadline_ms: timing.opt_u64(op_fields::DEADLINE_MS)?,
        on_deadline: timing.opt_key(op_fields::ON_DEADLINE)?,
    })
}

fn encode_timing(timing: &TransitionTiming) -> Vec<u8> {
    let mut t = TlvMap::new();
    if let Some(lag) = timing.lag_ms {
        t.put_u64(op_fields::LAG_MS, lag);
    }
    if let Some(deadline) = timing.deadline_ms {
        t.put_u64(op_fields::DEADLINE_MS, deadline);
    }
    if let Some(on) = &timing.on_deadline {
        t.put_str(op_fields::ON_DEADLINE, on.as_str());
    }
    t.encode()
}

fn form_of(fields: &Fields<'_>) -> Result<PredicateForm, CommandError> {
    let form = fields.u64(op_fields::FORM)?;
    let name = |n: u16| -> Result<Key, CommandError> { fields.key(n) };
    Ok(match form {
        0 => PredicateForm::AttrCmp {
            attr: name(op_fields::ATTR)?,
            op: fields
                .choice(op_fields::OP, &["eq", "ne", "gt", "gte", "lt", "lte"])
                .map(|i| ["eq", "ne", "gt", "gte", "lt", "lte"][usize::from(i)])
                .and_then(|t| {
                    CmpOp::parse(t).ok_or_else(|| fields.bad(op_fields::OP, "is not a comparison"))
                })?,
            value: fields.inline(op_fields::VALUE)?,
        },
        1 => PredicateForm::AttrPresent {
            attr: name(op_fields::ATTR)?,
        },
        2 => PredicateForm::CellCountGte {
            attr: name(op_fields::ATTR)?,
            k: fields.u64(op_fields::K)?,
        },
        3 => PredicateForm::CellFieldCountGte {
            attr: name(op_fields::ATTR)?,
            field: name(op_fields::FIELD)?,
            value: fields.inline(op_fields::VALUE)?,
            min: fields.u64(op_fields::MIN)?,
        },
        4 => PredicateForm::LatestCmp {
            attr: name(op_fields::ATTR)?,
            op: CmpOp::parse(&fields.text(op_fields::OP)?)
                .ok_or_else(|| fields.bad(op_fields::OP, "is not a comparison"))?,
            value: fields.inline(op_fields::VALUE)?,
        },
        5 => PredicateForm::EpochGte {
            attr: name(op_fields::ATTR)?,
            age_us: fields.i64(op_fields::AGE_US)?,
        },
        6 => PredicateForm::ChildrenState {
            success: fields.boolean(op_fields::SUCCESS)?,
            expect_all: fields.boolean(op_fields::EXPECT_ALL)?,
        },
        7 => PredicateForm::SetMember {
            attr: name(op_fields::ATTR)?,
            values: fields.inlines(op_fields::SET)?,
        },
        8 => PredicateForm::StrEq {
            attr: name(op_fields::ATTR)?,
            value: fields.text(op_fields::TEXT)?,
        },
        9 => PredicateForm::StrPrefix {
            attr: name(op_fields::ATTR)?,
            value: fields.text(op_fields::TEXT)?,
        },
        other => {
            return Err(invalid(
                format!("create_rule: form: 0..={}", PredicateForm::COUNT - 1),
                format!("got {other}"),
            ));
        }
    })
}

fn encode_form(form: &PredicateForm) -> (u16, TlvMap) {
    let mut t = TlvMap::new();
    let index = match form {
        PredicateForm::AttrCmp { attr, op, value } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put_str(op_fields::OP, op.name());
            t.put(op_fields::VALUE, value::inline(value));
            0
        }
        PredicateForm::AttrPresent { attr } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            1
        }
        PredicateForm::CellCountGte { attr, k } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put_u64(op_fields::K, *k);
            2
        }
        PredicateForm::CellFieldCountGte {
            attr,
            field,
            value,
            min,
        } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put_str(op_fields::FIELD, field.as_str());
            t.put(op_fields::VALUE, value::inline(value));
            t.put_u64(op_fields::MIN, *min);
            3
        }
        PredicateForm::LatestCmp { attr, op, value } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put_str(op_fields::OP, op.name());
            t.put(op_fields::VALUE, value::inline(value));
            4
        }
        PredicateForm::EpochGte { attr, age_us } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put(op_fields::AGE_US, age_us.to_le_bytes().to_vec());
            5
        }
        PredicateForm::ChildrenState {
            success,
            expect_all,
        } => {
            t.put_str(op_fields::SUCCESS, if *success { "true" } else { "false" });
            t.put_str(
                op_fields::EXPECT_ALL,
                if *expect_all { "true" } else { "false" },
            );
            6
        }
        PredicateForm::SetMember { attr, values } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put(
                op_fields::SET,
                encode_list(&values.iter().map(value::inline).collect::<Vec<_>>()),
            );
            7
        }
        PredicateForm::StrEq { attr, value } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put_str(op_fields::TEXT, value);
            8
        }
        PredicateForm::StrPrefix { attr, value } => {
            t.put_str(op_fields::ATTR, attr.as_str());
            t.put_str(op_fields::TEXT, value);
            9
        }
    };
    (index, t)
}

/// A grant's target as the `GRANT` frame carries it.
fn target_of(text: &str) -> Option<GrantTarget> {
    if text == "database" {
        return Some(GrantTarget::Database);
    }
    if let Some(key) = text.strip_prefix("graph:") {
        return Key::parse(key).ok().map(GrantTarget::Graph);
    }
    text.strip_prefix("node:")
        .and_then(|n| n.parse::<u32>().ok())
        .map(|n| GrantTarget::Node(lattice_core::ids::NodeId(n)))
}

fn target_text(target: &GrantTarget) -> String {
    match target {
        GrantTarget::Database => "database".to_string(),
        GrantTarget::Graph(key) => format!("graph:{key}"),
        GrantTarget::Node(node) => format!("node:{}", node.0),
    }
}

/// One op, from its entry.
pub fn decode_op(entry: &TlvMap) -> Result<SchemaOp, CommandError> {
    let kind_bytes = entry
        .get(schema_tags::KIND)
        .ok_or_else(|| invalid("an op needs a kind".to_string(), "tag 0x0121".to_string()))?;
    let kind = <[u8; 2]>::try_from(kind_bytes)
        .map(u16::from_le_bytes)
        .map_err(|_| {
            invalid(
                "an op's kind".to_string(),
                "is 2 bytes, little-endian".to_string(),
            )
        })?;
    let op = op_kinds::name(kind).ok_or_else(|| {
        invalid(
            format!("op kinds: {}", op_kinds::names().join(" | ")),
            format!("unknown op kind {kind}"),
        )
    })?;
    let f = Fields { t: entry, op };
    use op_fields as o;
    let built = |what: &str, e: SchemaError| -> CommandError {
        invalid(format!("{op}: {what}"), e.to_string())
    };
    let op = match kind {
        op_kinds::CREATE_GRAPH => {
            f.only(&[o::KEY, o::DISPLAY_NAME, o::CREATED_AT_US])?;
            SchemaOp::CreateGraph(GraphSchema {
                key: f.key(o::KEY)?,
                display_name: f.text(o::DISPLAY_NAME)?,
                created_at_us: f.i64(o::CREATED_AT_US)?,
            })
        }
        op_kinds::DROP_GRAPH => {
            f.only(&[o::KEY])?;
            SchemaOp::DropGraph {
                key: f.key(o::KEY)?,
            }
        }
        op_kinds::CREATE_ENUM => {
            f.only(&[o::KEY, o::VALUES])?;
            SchemaOp::CreateEnum(
                EnumType::new(f.key(o::KEY)?, keys(&f.texts(o::VALUES)?, &f, o::VALUES)?)
                    .map_err(|e| built("values", e))?,
            )
        }
        op_kinds::ADD_ENUM_VALUE => {
            f.only(&[o::ENUM_KEY, o::VALUE_KEY])?;
            SchemaOp::AddEnumValue {
                enum_key: f.key(o::ENUM_KEY)?,
                value: f.key(o::VALUE_KEY)?,
            }
        }
        op_kinds::DEPRECATE_ENUM_VALUE => {
            f.only(&[o::ENUM_KEY, o::VALUE_KEY])?;
            SchemaOp::DeprecateEnumValue {
                enum_key: f.key(o::ENUM_KEY)?,
                value: f.key(o::VALUE_KEY)?,
            }
        }
        op_kinds::REMOVE_ENUM_VALUE => {
            f.only(&[o::ENUM_KEY, o::VALUE_KEY])?;
            SchemaOp::RemoveEnumValue {
                enum_key: f.key(o::ENUM_KEY)?,
                value: f.key(o::VALUE_KEY)?,
            }
        }
        op_kinds::CREATE_RECORD => {
            f.only(&[o::KEY, o::FIELDS])?;
            let mut fields = Vec::new();
            for entry in f.entries(o::FIELDS)? {
                let one = Fields {
                    t: &entry,
                    op: "a record field",
                };
                one.only(&[o::NAME, o::TYPE])?;
                fields.push((one.key(o::NAME)?, one.elem_type(o::TYPE)?));
            }
            SchemaOp::CreateRecord(
                RecordType::new(f.key(o::KEY)?, fields).map_err(|e| built("fields", e))?,
            )
        }
        op_kinds::ADD_RECORD_FIELD => {
            f.only(&[o::RECORD_KEY, o::NAME, o::TYPE])?;
            SchemaOp::AddRecordField {
                record_key: f.key(o::RECORD_KEY)?,
                name: f.key(o::NAME)?,
                elem: f.elem_type(o::TYPE)?,
            }
        }
        op_kinds::REMOVE_RECORD_FIELD => {
            f.only(&[o::RECORD_KEY, o::FIELD])?;
            SchemaOp::RemoveRecordField {
                record_key: f.key(o::RECORD_KEY)?,
                field: f.key(o::FIELD)?,
            }
        }
        op_kinds::CREATE_KEY_TYPE => {
            f.only(&[o::KEY, o::DENSITY, o::AXIS])?;
            SchemaOp::CreateKeyType(KeyTypeDef {
                key: f.key(o::KEY)?,
                density: match f.choice(o::DENSITY, &["dense", "sparse"])? {
                    0 => Density::Dense,
                    _ => Density::Sparse,
                },
                axis: match f.choice(o::AXIS, &["ordinal", "temporal"])? {
                    0 => AxisKind::Ordinal,
                    _ => AxisKind::Temporal,
                },
            })
        }
        op_kinds::CREATE_ATTRIBUTE => {
            f.only(&[
                o::KEY,
                o::TYPE,
                o::REQUIRED,
                o::DEFAULT,
                o::CODEC,
                o::MONOTONICITY,
                o::WRITE_SCOPE,
            ])?;
            SchemaOp::CreateAttribute(AttributeDef {
                key: f.key(o::KEY)?,
                attr_type: f.attr_type(o::TYPE)?,
                required: f.boolean(o::REQUIRED)?,
                default: f.opt_inline(o::DEFAULT)?,
                codec_override: f.opt_text(o::CODEC)?,
                monotonicity: match f
                    .choice(o::MONOTONICITY, &["none", "increasing", "decreasing"])?
                {
                    0 => Monotonicity::None,
                    1 => Monotonicity::Increasing,
                    _ => Monotonicity::Decreasing,
                },
                write_scope: f.opt_text(o::WRITE_SCOPE)?,
            })
        }
        op_kinds::ALTER_ATTRIBUTE_CODEC => {
            f.only(&[o::KEY, o::CODEC])?;
            SchemaOp::AlterAttributeCodec {
                attr_key: f.key(o::KEY)?,
                codec: f.text(o::CODEC)?,
            }
        }
        op_kinds::CREATE_ATTRIBUTE_SET => {
            f.only(&[o::KEY, o::SET_KIND, o::MEMBERS, o::WRITE_SCOPE])?;
            SchemaOp::CreateAttributeSet(AttributeSet {
                key: f.key(o::KEY)?,
                kind: match f.choice(o::SET_KIND, &["scalar", "table"])? {
                    0 => SetKind::ScalarSet,
                    _ => SetKind::TableSet,
                },
                members: keys(&f.texts(o::MEMBERS)?, &f, o::MEMBERS)?,
                write_scope: f.opt_text(o::WRITE_SCOPE)?,
            })
        }
        op_kinds::CREATE_STATE_MODEL => {
            f.only(&[o::KEY, o::CLASS, o::INITIAL, o::STATES])?;
            let mut states = Vec::new();
            for entry in f.entries(o::STATES)? {
                states.push(state_of(&Fields {
                    t: &entry,
                    op: "a state",
                })?);
            }
            SchemaOp::CreateStateModel(
                StateModel::new(
                    f.key(o::KEY)?,
                    match f.choice(o::CLASS, &["finalizing", "endless"])? {
                        0 => ModelClass::Finalizing,
                        _ => ModelClass::Endless,
                    },
                    states,
                    f.key(o::INITIAL)?,
                )
                .map_err(|e| built("states", e))?,
            )
        }
        op_kinds::ADD_STATE => {
            f.only(&[o::MODEL_KEY, o::STATE])?;
            SchemaOp::AddState {
                model_key: f.key(o::MODEL_KEY)?,
                state: state_of(&Fields {
                    t: &f.entry(o::STATE)?,
                    op: "a state",
                })?,
            }
        }
        op_kinds::ADD_TRANSITION => {
            f.only(&[
                o::KEY,
                o::MODEL_KEY,
                o::FROM,
                o::TO,
                o::REQUIREMENTS,
                o::ACTORS,
                o::PAYLOAD_TYPE,
                o::TIMING,
                o::EFFECTS,
            ])?;
            let mut actors = Vec::new();
            for actor in f.texts(o::ACTORS)? {
                actors.push(ActorClass::parse(&actor).ok_or_else(|| {
                    f.bad(o::ACTORS, &format!("{actor:?} is not an actor class"))
                })?);
            }
            let mut effects = Vec::new();
            for entry in f.entries(o::EFFECTS)? {
                let one = Fields {
                    t: &entry,
                    op: "an effect",
                };
                one.only(&[o::EFFECT, o::INSTANCE_OF])?;
                effects.push(
                    Effect::parse(&one.text(o::EFFECT)?, one.opt_key(o::INSTANCE_OF)?)
                        .ok_or_else(|| one.bad(o::EFFECT, "is not an effect"))?,
                );
            }
            SchemaOp::AddTransition(
                Transition::new(
                    f.key(o::KEY)?,
                    f.key(o::MODEL_KEY)?,
                    f.key(o::FROM)?,
                    f.key(o::TO)?,
                    keys(&f.texts(o::REQUIREMENTS)?, &f, o::REQUIREMENTS)?,
                    actors,
                    f.opt_key(o::PAYLOAD_TYPE)?,
                    timing_of(&f)?,
                    effects,
                )
                .map_err(|e| built("the transition", e))?,
            )
        }
        op_kinds::ALTER_TRANSITION_TIMING => {
            f.only(&[o::TRANSITION_KEY, o::TIMING])?;
            SchemaOp::AlterTransitionTiming {
                transition_key: f.key(o::TRANSITION_KEY)?,
                timing: timing_of(&f)?,
            }
        }
        op_kinds::DEPRECATE_STATE => {
            f.only(&[o::MODEL_KEY, o::STATE_KEY])?;
            SchemaOp::DeprecateState {
                model_key: f.key(o::MODEL_KEY)?,
                state_key: f.key(o::STATE_KEY)?,
            }
        }
        op_kinds::REMOVE_STATE => {
            f.only(&[o::MODEL_KEY, o::STATE_KEY])?;
            SchemaOp::RemoveState {
                model_key: f.key(o::MODEL_KEY)?,
                state_key: f.key(o::STATE_KEY)?,
            }
        }
        op_kinds::CREATE_NODE_TYPE => {
            f.only(&[
                o::KEY,
                o::DISPLAY_NAME,
                o::PARENT_TYPE,
                o::STATE_MODEL,
                o::ATTRIBUTE_SETS,
                o::KEY_TYPE,
                o::STATE_LOCKS,
            ])?;
            let mut state_locks = Vec::new();
            for entry in f.entries(o::STATE_LOCKS)? {
                let one = Fields {
                    t: &entry,
                    op: "a state lock",
                };
                one.only(&[o::LOCK_STATE, o::WRITABLE_SETS])?;
                state_locks.push(StateLock {
                    state: one.key(o::LOCK_STATE)?,
                    writable_sets: keys(&one.texts(o::WRITABLE_SETS)?, &one, o::WRITABLE_SETS)?,
                });
            }
            SchemaOp::CreateNodeType(NodeType {
                key: f.key(o::KEY)?,
                display_name: f.text(o::DISPLAY_NAME)?,
                parent_type: f.opt_key(o::PARENT_TYPE)?,
                state_model: f.key(o::STATE_MODEL)?,
                attribute_sets: keys(&f.texts(o::ATTRIBUTE_SETS)?, &f, o::ATTRIBUTE_SETS)?,
                key_type: f.key(o::KEY_TYPE)?,
                state_locks,
            })
        }
        op_kinds::DEPRECATE_NODE_TYPE => {
            f.only(&[o::TYPE_KEY])?;
            SchemaOp::DeprecateNodeType {
                type_key: f.key(o::TYPE_KEY)?,
            }
        }
        op_kinds::CREATE_INDEX => {
            f.only(&[o::KEY, o::INDEX_KIND, o::ON])?;
            let kind = f.choice(
                o::INDEX_KIND,
                &["by_state", "attr_presence", "set_presence"],
            )?;
            let name = ["by_state", "attr_presence", "set_presence"][usize::from(kind)];
            SchemaOp::CreateIndex(IndexDef {
                key: f.key(o::KEY)?,
                kind: IndexKind::parse(name, f.key(o::ON)?)
                    .ok_or_else(|| f.bad(o::INDEX_KIND, "is not an index kind"))?,
            })
        }
        op_kinds::DROP_INDEX => {
            f.only(&[o::KEY])?;
            SchemaOp::DropIndex {
                index_key: f.key(o::KEY)?,
            }
        }
        op_kinds::CREATE_RULE => {
            f.only(&[
                o::KEY,
                o::FORM,
                o::ATTR,
                o::OP,
                o::VALUE,
                o::K,
                o::FIELD,
                o::MIN,
                o::AGE_US,
                o::SUCCESS,
                o::EXPECT_ALL,
                o::SET,
                o::TEXT,
            ])?;
            SchemaOp::CreateRule(NamedRule {
                key: f.key(o::KEY)?,
                form: form_of(&f)?,
            })
        }
        op_kinds::REMOVE_RULE => {
            f.only(&[o::KEY])?;
            SchemaOp::RemoveRule {
                rule_key: f.key(o::KEY)?,
            }
        }
        op_kinds::CREATE_ROLE => {
            f.only(&[o::KEY, o::SCOPES])?;
            let mut scopes = Vec::new();
            for scope in f.texts(o::SCOPES)? {
                scopes.push(
                    Scope::parse(&scope)
                        .ok_or_else(|| f.bad(o::SCOPES, &format!("{scope:?} is not a scope")))?,
                );
            }
            SchemaOp::CreateRole(Role {
                key: f.key(o::KEY)?,
                scopes,
            })
        }
        op_kinds::GRANT | op_kinds::REVOKE => {
            f.only(&[o::ROLE, o::SUBJECT, o::TARGET])?;
            let role = f.key(o::ROLE)?;
            let subject = f.text(o::SUBJECT)?;
            if kind == op_kinds::GRANT {
                SchemaOp::GrantOp(Grant {
                    role,
                    subject,
                    target: target_of(&f.text(o::TARGET)?)
                        .ok_or_else(|| f.bad(o::TARGET, "is not a grant target"))?,
                })
            } else {
                SchemaOp::Revoke {
                    role,
                    subject,
                    target: target_of(&f.text(o::TARGET)?)
                        .ok_or_else(|| f.bad(o::TARGET, "is not a grant target"))?,
                }
            }
        }
        op_kinds::DEPRECATE_ATTRIBUTE => {
            f.only(&[o::KEY])?;
            SchemaOp::DeprecateAttribute {
                attr_key: f.key(o::KEY)?,
            }
        }
        op_kinds::REMOVE_ATTRIBUTE => {
            f.only(&[o::KEY])?;
            SchemaOp::RemoveAttribute {
                attr_key: f.key(o::KEY)?,
            }
        }
        op_kinds::ALTER_NODE_TYPE => {
            f.only(&[o::TYPE_KEY, o::ADD_SETS, o::REMOVE_SETS])?;
            SchemaOp::AlterNodeType {
                type_key: f.key(o::TYPE_KEY)?,
                add_sets: keys(
                    &f.opt_texts(o::ADD_SETS)?.unwrap_or_default(),
                    &f,
                    o::ADD_SETS,
                )?,
                remove_sets: keys(
                    &f.opt_texts(o::REMOVE_SETS)?.unwrap_or_default(),
                    &f,
                    o::REMOVE_SETS,
                )?,
            }
        }
        _ => unreachable!("every kind is named above"),
    };
    Ok(op)
}

fn keys(texts: &[String], f: &Fields<'_>, tag: u16) -> Result<Vec<Key>, CommandError> {
    texts
        .iter()
        .map(|text| {
            Key::parse(text).map_err(|e| f.bad(tag, &format!("{text:?} is not a key: {e}")))
        })
        .collect()
}

/// The ops of a `SCHEMA_TXN` or `SCHEMA_PLAN` frame.
pub fn decode_ops(bytes: &[u8]) -> Result<Vec<SchemaOp>, CommandError> {
    let mut out = Vec::new();
    for entry in
        decode_list(bytes).map_err(|e| invalid("ops: a list".to_string(), e.to_string()))?
    {
        let t = TlvMap::decode(entry)
            .map_err(|e| invalid("ops: an entry is a TLV".to_string(), e.to_string()))?;
        out.push(decode_op(&t)?);
    }
    Ok(out)
}

/// One op's fields, without its kind.
fn fields_of(op: &SchemaOp) -> TlvMap {
    use op_fields as o;
    let mut t = TlvMap::new();
    let boolean = |b: bool| if b { "true" } else { "false" };
    match op {
        SchemaOp::CreateGraph(g) => {
            t.put_str(o::KEY, g.key.as_str());
            t.put_str(o::DISPLAY_NAME, &g.display_name);
            t.put(o::CREATED_AT_US, g.created_at_us.to_le_bytes().to_vec());
        }
        SchemaOp::DropGraph { key } => t.put_str(o::KEY, key.as_str()),
        SchemaOp::CreateEnum(e) => {
            t.put_str(o::KEY, e.key.as_str());
            put_keys(&mut t, o::VALUES, &e.values);
        }
        SchemaOp::AddEnumValue { enum_key, value }
        | SchemaOp::DeprecateEnumValue { enum_key, value }
        | SchemaOp::RemoveEnumValue { enum_key, value } => {
            t.put_str(o::ENUM_KEY, enum_key.as_str());
            t.put_str(o::VALUE_KEY, value.as_str());
        }
        SchemaOp::CreateRecord(r) => {
            t.put_str(o::KEY, r.key.as_str());
            t.put(
                o::FIELDS,
                encode_list(
                    &r.fields
                        .iter()
                        .map(|(name, elem)| {
                            let mut one = TlvMap::new();
                            one.put_str(o::NAME, name.as_str());
                            one.put_str(o::TYPE, &lattice_tx::read::elem_name(elem));
                            one.encode()
                        })
                        .collect::<Vec<_>>(),
                ),
            );
        }
        SchemaOp::AddRecordField {
            record_key,
            name,
            elem,
        } => {
            t.put_str(o::RECORD_KEY, record_key.as_str());
            t.put_str(o::NAME, name.as_str());
            t.put_str(o::TYPE, &lattice_tx::read::elem_name(elem));
        }
        SchemaOp::RemoveRecordField { record_key, field } => {
            t.put_str(o::RECORD_KEY, record_key.as_str());
            t.put_str(o::FIELD, field.as_str());
        }
        SchemaOp::CreateKeyType(k) => {
            t.put_str(o::KEY, k.key.as_str());
            t.put_str(o::DENSITY, k.density.name());
            t.put_str(o::AXIS, k.axis.name());
        }
        SchemaOp::CreateAttribute(a) => {
            t.put_str(o::KEY, a.key.as_str());
            t.put_str(o::TYPE, &lattice_tx::read::type_name(&a.attr_type));
            t.put_str(o::REQUIRED, boolean(a.required));
            if let Some(d) = &a.default {
                t.put(o::DEFAULT, value::inline(d));
            }
            if let Some(c) = &a.codec_override {
                t.put_str(o::CODEC, c);
            }
            t.put_str(o::MONOTONICITY, a.monotonicity.name());
            if let Some(w) = &a.write_scope {
                t.put_str(o::WRITE_SCOPE, w);
            }
        }
        SchemaOp::AlterAttributeCodec { attr_key, codec } => {
            t.put_str(o::KEY, attr_key.as_str());
            t.put_str(o::CODEC, codec);
        }
        SchemaOp::CreateAttributeSet(s) => {
            t.put_str(o::KEY, s.key.as_str());
            t.put_str(o::SET_KIND, s.kind.name());
            put_keys(&mut t, o::MEMBERS, &s.members);
            if let Some(w) = &s.write_scope {
                t.put_str(o::WRITE_SCOPE, w);
            }
        }
        SchemaOp::CreateStateModel(m) => {
            t.put_str(o::KEY, m.key.as_str());
            t.put_str(o::CLASS, m.class.name());
            t.put_str(o::INITIAL, m.initial.as_str());
            t.put(
                o::STATES,
                encode_list(&m.states.iter().map(encode_state).collect::<Vec<_>>()),
            );
        }
        SchemaOp::AddState { model_key, state } => {
            t.put_str(o::MODEL_KEY, model_key.as_str());
            t.put(o::STATE, encode_state(state));
        }
        SchemaOp::AddTransition(tr) => {
            t.put_str(o::KEY, tr.key.as_str());
            t.put_str(o::MODEL_KEY, tr.model.as_str());
            t.put_str(o::FROM, tr.from.as_str());
            t.put_str(o::TO, tr.to.as_str());
            put_keys(&mut t, o::REQUIREMENTS, &tr.requirements);
            t.put(
                o::ACTORS,
                encode_list(
                    &tr.actors
                        .iter()
                        .map(|a| a.name().as_bytes().to_vec())
                        .collect::<Vec<_>>(),
                ),
            );
            if let Some(p) = &tr.payload_type {
                t.put_str(o::PAYLOAD_TYPE, p.as_str());
            }
            t.put(o::TIMING, encode_timing(&tr.timing));
            t.put(
                o::EFFECTS,
                encode_list(
                    &tr.effects
                        .iter()
                        .map(|e| {
                            let mut one = TlvMap::new();
                            one.put_str(o::EFFECT, e.name());
                            if let Some(i) = e.instance_of() {
                                one.put_str(o::INSTANCE_OF, i.as_str());
                            }
                            one.encode()
                        })
                        .collect::<Vec<_>>(),
                ),
            );
        }
        SchemaOp::AlterTransitionTiming {
            transition_key,
            timing,
        } => {
            t.put_str(o::TRANSITION_KEY, transition_key.as_str());
            t.put(o::TIMING, encode_timing(timing));
        }
        SchemaOp::DeprecateState {
            model_key,
            state_key,
        }
        | SchemaOp::RemoveState {
            model_key,
            state_key,
        } => {
            t.put_str(o::MODEL_KEY, model_key.as_str());
            t.put_str(o::STATE_KEY, state_key.as_str());
        }
        SchemaOp::CreateNodeType(n) => {
            t.put_str(o::KEY, n.key.as_str());
            t.put_str(o::DISPLAY_NAME, &n.display_name);
            if let Some(p) = &n.parent_type {
                t.put_str(o::PARENT_TYPE, p.as_str());
            }
            t.put_str(o::STATE_MODEL, n.state_model.as_str());
            put_keys(&mut t, o::ATTRIBUTE_SETS, &n.attribute_sets);
            t.put_str(o::KEY_TYPE, n.key_type.as_str());
            t.put(
                o::STATE_LOCKS,
                encode_list(
                    &n.state_locks
                        .iter()
                        .map(|l| {
                            let mut one = TlvMap::new();
                            one.put_str(o::LOCK_STATE, l.state.as_str());
                            one.put(
                                o::WRITABLE_SETS,
                                encode_list(
                                    &l.writable_sets
                                        .iter()
                                        .map(|k| k.as_str().as_bytes().to_vec())
                                        .collect::<Vec<_>>(),
                                ),
                            );
                            one.encode()
                        })
                        .collect::<Vec<_>>(),
                ),
            );
        }
        SchemaOp::DeprecateNodeType { type_key } => t.put_str(o::TYPE_KEY, type_key.as_str()),
        SchemaOp::CreateIndex(i) => {
            t.put_str(o::KEY, i.key.as_str());
            t.put_str(o::INDEX_KIND, i.kind.name());
            t.put_str(o::ON, i.kind.on().as_str());
        }
        SchemaOp::DropIndex { index_key } => t.put_str(o::KEY, index_key.as_str()),
        SchemaOp::CreateRule(r) => {
            let (index, form) = encode_form(&r.form);
            t.put_str(o::KEY, r.key.as_str());
            t.put_u64(o::FORM, u64::from(index));
            t.extend(form);
        }
        SchemaOp::RemoveRule { rule_key } => t.put_str(o::KEY, rule_key.as_str()),
        SchemaOp::CreateRole(r) => {
            t.put_str(o::KEY, r.key.as_str());
            t.put(
                o::SCOPES,
                encode_list(
                    &r.scopes
                        .iter()
                        .map(|s| s.name().as_bytes().to_vec())
                        .collect::<Vec<_>>(),
                ),
            );
        }
        SchemaOp::GrantOp(g) => {
            t.put_str(o::ROLE, g.role.as_str());
            t.put_str(o::SUBJECT, &g.subject);
            t.put_str(o::TARGET, &target_text(&g.target));
        }
        SchemaOp::Revoke {
            role,
            subject,
            target,
        } => {
            t.put_str(o::ROLE, role.as_str());
            t.put_str(o::SUBJECT, subject);
            t.put_str(o::TARGET, &target_text(target));
        }
        SchemaOp::DeprecateAttribute { attr_key } | SchemaOp::RemoveAttribute { attr_key } => {
            t.put_str(o::KEY, attr_key.as_str())
        }
        SchemaOp::AlterNodeType {
            type_key,
            add_sets,
            remove_sets,
        } => {
            t.put_str(o::TYPE_KEY, type_key.as_str());
            put_keys(&mut t, o::ADD_SETS, add_sets);
            put_keys(&mut t, o::REMOVE_SETS, remove_sets);
        }
    }
    t
}

/// A list of keys as the wire's list form.
fn put_keys(t: &mut TlvMap, tag: u16, keys: &[Key]) {
    t.put(
        tag,
        encode_list(
            &keys
                .iter()
                .map(|k| k.as_str().as_bytes().to_vec())
                .collect::<Vec<_>>(),
        ),
    );
}

/// One op's kind.
pub fn kind_of(op: &SchemaOp) -> u16 {
    use op_kinds as k;
    match op {
        SchemaOp::CreateGraph(_) => k::CREATE_GRAPH,
        SchemaOp::DropGraph { .. } => k::DROP_GRAPH,
        SchemaOp::CreateEnum(_) => k::CREATE_ENUM,
        SchemaOp::AddEnumValue { .. } => k::ADD_ENUM_VALUE,
        SchemaOp::DeprecateEnumValue { .. } => k::DEPRECATE_ENUM_VALUE,
        SchemaOp::RemoveEnumValue { .. } => k::REMOVE_ENUM_VALUE,
        SchemaOp::CreateRecord(_) => k::CREATE_RECORD,
        SchemaOp::AddRecordField { .. } => k::ADD_RECORD_FIELD,
        SchemaOp::RemoveRecordField { .. } => k::REMOVE_RECORD_FIELD,
        SchemaOp::CreateKeyType(_) => k::CREATE_KEY_TYPE,
        SchemaOp::CreateAttribute(_) => k::CREATE_ATTRIBUTE,
        SchemaOp::AlterAttributeCodec { .. } => k::ALTER_ATTRIBUTE_CODEC,
        SchemaOp::CreateAttributeSet(_) => k::CREATE_ATTRIBUTE_SET,
        SchemaOp::CreateStateModel(_) => k::CREATE_STATE_MODEL,
        SchemaOp::AddState { .. } => k::ADD_STATE,
        SchemaOp::AddTransition(_) => k::ADD_TRANSITION,
        SchemaOp::AlterTransitionTiming { .. } => k::ALTER_TRANSITION_TIMING,
        SchemaOp::DeprecateState { .. } => k::DEPRECATE_STATE,
        SchemaOp::RemoveState { .. } => k::REMOVE_STATE,
        SchemaOp::CreateNodeType(_) => k::CREATE_NODE_TYPE,
        SchemaOp::DeprecateNodeType { .. } => k::DEPRECATE_NODE_TYPE,
        SchemaOp::CreateIndex(_) => k::CREATE_INDEX,
        SchemaOp::DropIndex { .. } => k::DROP_INDEX,
        SchemaOp::CreateRule(_) => k::CREATE_RULE,
        SchemaOp::RemoveRule { .. } => k::REMOVE_RULE,
        SchemaOp::CreateRole(_) => k::CREATE_ROLE,
        SchemaOp::GrantOp(_) => k::GRANT,
        SchemaOp::Revoke { .. } => k::REVOKE,
        SchemaOp::DeprecateAttribute { .. } => k::DEPRECATE_ATTRIBUTE,
        SchemaOp::RemoveAttribute { .. } => k::REMOVE_ATTRIBUTE,
        SchemaOp::AlterNodeType { .. } => k::ALTER_NODE_TYPE,
    }
}

/// One op as an entry.
pub fn encode_op(op: &SchemaOp) -> Vec<u8> {
    let mut t = fields_of(op);
    t.put(schema_tags::KIND, kind_of(op).to_le_bytes().to_vec());
    t.encode()
}

/// The ops of a `SCHEMA_TXN` or `SCHEMA_PLAN` frame: the `ops` tag's value.
pub fn encode_ops(ops: &[SchemaOp]) -> Vec<u8> {
    encode_list(&ops.iter().map(encode_op).collect::<Vec<_>>())
}

/// `SCHEMA_PLAN`'s ACK: what the catalog would do with each op, and the
/// schema epoch it would leave.
pub fn plan_payload(results: &[OpResult], schema_epoch: u64) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = results
        .iter()
        .map(|r| {
            let mut one = TlvMap::new();
            one.put_u64(schema_tags::OP_INDEX, r.op_index as u64);
            one.put_str(
                schema_tags::ACCEPTED,
                if r.accepted { "true" } else { "false" },
            );
            if let Some(e) = &r.error {
                one.put_str(schema_tags::ERROR, &e.to_string());
            }
            if let Some(v) = &r.r13 {
                one.put_str(schema_tags::RULE, v.rule);
                one.put_str(schema_tags::PATH, &v.path);
            }
            one.encode()
        })
        .collect();
    let mut t = TlvMap::new();
    t.put(schema_tags::RESULTS, encode_list(&rows));
    t.put_u64(schema_tags::SCHEMA_EPOCH, schema_epoch);
    t.encode()
}

/// One planned op's outcome, as a result entry reads back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    pub op_index: usize,
    pub accepted: bool,
    pub error: Option<String>,
    pub r13: Option<(String, String)>,
}

/// SCHEMA_PLAN's ACK apart: a row an op, in order.
pub fn decode_results(t: &TlvMap) -> Result<Vec<PlanRow>, CommandError> {
    let bytes = t
        .get(schema_tags::RESULTS)
        .ok_or_else(|| invalid("results: a list".to_string(), "is required".to_string()))?;
    let mut out = Vec::new();
    for entry in
        decode_list(bytes).map_err(|e| invalid("results: a list".to_string(), e.to_string()))?
    {
        let one = TlvMap::decode(entry)
            .map_err(|e| invalid("results: an entry is a TLV".to_string(), e.to_string()))?;
        let index = one
            .get_u64(schema_tags::OP_INDEX)
            .and_then(|i| usize::try_from(i).ok())
            .ok_or_else(|| invalid("results: op_index".to_string(), "is a u32".to_string()))?;
        let accepted = matches!(one.get_str(schema_tags::ACCEPTED), Some("true" | "1"));
        out.push(PlanRow {
            op_index: index,
            accepted,
            error: one.get_str(schema_tags::ERROR).map(str::to_string),
            r13: one.get_str(schema_tags::RULE).map(|rule| {
                (
                    rule.to_string(),
                    one.get_str(schema_tags::PATH).unwrap_or("").to_string(),
                )
            }),
        });
    }
    Ok(out)
}

/// `SCHEMA_TXN`'s ACK: the schema epoch the txn brought.
pub fn schema_ack_payload(schema_epoch: u64) -> Vec<u8> {
    let mut t = TlvMap::new();
    t.put_u64(schema_tags::SCHEMA_EPOCH, schema_epoch);
    t.encode()
}

/// The error of a payload that cannot be built: internal, named.
pub fn payload_error(what: &'static str, e: impl fmt::Display) -> CommandError {
    CommandError {
        code: codes::INTERNAL,
        hint: String::new(),
        detail: format!("{what}: {e}"),
    }
}

/// A test's view of an op: its kind's name.
pub trait SchemaOpExt {
    fn as_str(&self) -> &'static str;
}

impl SchemaOpExt for SchemaOp {
    fn as_str(&self) -> &'static str {
        op_kinds::name(kind_of(self)).unwrap_or("an unknown kind")
    }
}
