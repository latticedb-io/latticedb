//! The durable op-log (SPEC-03 §3 catalog blob) carries the DEC-07 / DEC-08
//! ops under new tags, and a deprecations blob written before DEC-07 — one
//! that ends after the node types — still decodes.

use lattice_schema::key::Key;
use lattice_schema::opslog::{decode_deprecations, decode_ops, encode_deprecations, encode_ops};
use lattice_schema::txn::{Deprecations, SchemaOp};

fn key(s: &str) -> Key {
    Key::parse(s).expect("key")
}

#[test]
fn the_dec_ops_round_trip_through_the_op_log() {
    let ops = vec![
        SchemaOp::DeprecateAttribute {
            attr_key: key("estimate"),
        },
        SchemaOp::RemoveAttribute {
            attr_key: key("loose"),
        },
        SchemaOp::AlterNodeType {
            type_key: key("task"),
            add_sets: vec![key("task_cost"), key("task_meta")],
            remove_sets: vec![key("task_table")],
        },
        SchemaOp::AlterNodeType {
            type_key: key("empty"),
            add_sets: vec![],
            remove_sets: vec![],
        },
    ];
    let bytes = encode_ops(&ops);
    assert_eq!(decode_ops(&bytes).expect("decodes"), ops);
    assert_eq!(
        encode_ops(&decode_ops(&bytes).expect("decodes")),
        bytes,
        "byte-stable"
    );
    // Tags 29-31: appended after the 28 the frozen registry numbered.
    assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 29);
}

#[test]
fn a_deprecations_blob_from_before_dec_07_still_decodes() {
    let mut d = Deprecations::default();
    d.enum_values.insert((key("prio"), key("high")));
    d.states.insert((key("task_flow"), key("done")));
    d.node_types.insert(key("subtask"));
    let full = encode_deprecations(&d);
    assert_eq!(decode_deprecations(&full).expect("decodes"), d);

    // Cut the attribute section (its u32 count) off: what an earlier alpha wrote.
    let earlier = full[..full.len() - 4].to_vec();
    assert_eq!(
        decode_deprecations(&earlier).expect("an older blob decodes"),
        d,
        "ending after the node types means: no deprecated attributes"
    );

    d.attributes.insert(key("estimate"));
    let full = encode_deprecations(&d);
    assert_eq!(decode_deprecations(&full).expect("decodes"), d);
}
