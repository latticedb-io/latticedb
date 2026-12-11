//! The fields an ACK gained (SPEC-02 §12.55, DEC-45): what ROW_APPEND and
//! ACTION answer beyond `node` — written by the host at the end of the ACK,
//! read by the client. A reader that does not know a tag never reads it.

use crate::commands::CommandError;
use crate::control::tags as c;
use crate::tlv::{TlvMap, decode_list, encode_list};

fn malformed(what: impl std::fmt::Display) -> CommandError {
    CommandError {
        code: crate::commands::codes::INTERNAL,
        hint: "the reply to ACTION".into(),
        detail: what.to_string(),
    }
}

/// ROW_APPEND's: the first key written, and how many cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appended {
    pub first_k: u64,
    pub count: u32,
}

/// ROW_APPEND's fields, into its ACK.
pub fn put_appended(t: &mut TlvMap, appended: &Appended) {
    t.put_u64(c::FIRST_K, appended.first_k);
    t.put(c::COUNT, appended.count.to_le_bytes().to_vec());
}

/// ROW_APPEND's fields, read from its ACK. `None` when the ACK carries
/// neither — a host of the minor before them.
pub fn decode_appended(t: &TlvMap) -> Result<Option<Appended>, CommandError> {
    // One without the other is not an ACK of this minor: it is malformed.
    // `count` is a u32: four bytes, the width the registry declares (SPEC-02
    // §12.56) — eight are not a count.
    let count = |t: &TlvMap| t.get(c::COUNT).and_then(|b| <[u8; 4]>::try_from(b).ok());
    let (first_k, count) = match (t.get_u64(c::FIRST_K), count(t)) {
        (Some(first_k), Some(count)) => (first_k, u32::from_le_bytes(count)),
        (None, None) => return Ok(None),
        (Some(_), None) if t.get(c::COUNT).is_some() => {
            return Err(malformed("`count` is not a u32: not four bytes"));
        }
        (Some(_), None) => return Err(malformed("`count` is missing beside `first_k`")),
        (None, Some(_)) => return Err(malformed("`first_k` is missing beside `count`")),
    };
    Ok(Some(Appended { first_k, count }))
}

/// ACTION's: the state the node left, what an effect spawned, and what was
/// cancelled — each a sibling and the engine's reason for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acted {
    pub from: String,
    pub spawned: Vec<u32>,
    /// `(node, reason)`.
    pub cancelled: Vec<(u32, String)>,
}

/// ACTION's fields, into its ACK.
pub fn put_acted(t: &mut TlvMap, acted: &Acted) {
    t.put_str(c::FROM, &acted.from);
    let spawned: Vec<Vec<u8>> = acted
        .spawned
        .iter()
        .map(|node| node.to_le_bytes().to_vec())
        .collect();
    t.put(c::SPAWNED, encode_list(&spawned));
    let cancelled: Vec<Vec<u8>> = acted
        .cancelled
        .iter()
        .map(|(node, reason)| {
            let mut one = TlvMap::new();
            one.put(c::NODE, node.to_le_bytes().to_vec());
            one.put_str(c::REASON, reason);
            one.encode()
        })
        .collect();
    t.put(c::CANCELLED, encode_list(&cancelled));
}

/// ACTION's fields, read from its ACK. `None` when the ACK carries none of
/// them — a host of the minor before them.
pub fn decode_acted(t: &TlvMap) -> Result<Option<Acted>, CommandError> {
    let Some(from) = t.get_str(c::FROM) else {
        if t.get(c::SPAWNED).is_some() || t.get(c::CANCELLED).is_some() {
            return Err(malformed("`from` is missing beside its lists"));
        }
        return Ok(None);
    };
    let mut spawned = Vec::new();
    for item in decode_list(t.get(c::SPAWNED).unwrap_or(&[]))
        .map_err(|e| malformed(format!("`spawned` is not a list: {e}")))?
    {
        let bytes = <[u8; 4]>::try_from(item)
            .map_err(|_| malformed("an entry of `spawned` is not a u32: not four bytes"))?;
        spawned.push(u32::from_le_bytes(bytes));
    }
    let mut cancelled = Vec::new();
    for item in decode_list(t.get(c::CANCELLED).unwrap_or(&[]))
        .map_err(|e| malformed(format!("`cancelled` is not a list: {e}")))?
    {
        let one = TlvMap::decode(item)
            .map_err(|e| malformed(format!("an entry of `cancelled` is not a TLV: {e}")))?;
        let node = one
            .get(c::NODE)
            .ok_or_else(|| malformed("an entry of `cancelled` names no node"))?;
        let node = <[u8; 4]>::try_from(node)
            .map(u32::from_le_bytes)
            .map_err(|_| malformed("an entry of `cancelled` names a node that is not a u32"))?;
        let reason = std::str::from_utf8(
            one.get(c::REASON)
                .ok_or_else(|| malformed("an entry of `cancelled` names no reason"))?,
        )
        .map_err(|_| malformed("an entry of `cancelled` has a reason that is not utf8"))?
        .to_string();
        cancelled.push((node, reason));
    }
    Ok(Some(Acted {
        from: from.to_string(),
        spawned,
        cancelled,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fields read back as they were written; an ACK without them reads
    /// as none, never as zeroes; a list without its `from` is refused.
    #[test]
    fn the_acks_fields_round_trip_and_an_old_ack_reads_as_none() {
        let mut t = TlvMap::new();
        put_appended(
            &mut t,
            &Appended {
                first_k: 7,
                count: 3,
            },
        );
        assert_eq!(
            decode_appended(&t),
            Ok(Some(Appended {
                first_k: 7,
                count: 3
            }))
        );
        assert_eq!(decode_appended(&TlvMap::new()), Ok(None));
        // A u32 is four bytes on the wire (SPEC-02 §12.56): the eight-byte
        // form does not decode — no second encoding.
        assert_eq!(t.get(c::COUNT), Some(3u32.to_le_bytes().as_slice()));
        let mut eight = TlvMap::new();
        eight.put_u64(c::FIRST_K, 7);
        eight.put(c::COUNT, 3u64.to_le_bytes().to_vec());
        assert!(
            decode_appended(&eight).is_err(),
            "`count` in eight bytes is not a count"
        );

        let acted = Acted {
            from: "open".into(),
            spawned: vec![4, 9],
            cancelled: vec![(2, "close".into())],
        };
        let mut t = TlvMap::new();
        put_acted(&mut t, &acted);
        assert_eq!(decode_acted(&t), Ok(Some(acted.clone())));
        let spawned = decode_list(t.get(c::SPAWNED).expect("the list")).expect("a list");
        assert_eq!(
            spawned,
            vec![4u32.to_le_bytes().as_slice(), 9u32.to_le_bytes().as_slice()]
        );
        let cancelled = decode_list(t.get(c::CANCELLED).expect("the list")).expect("a list");
        let one = TlvMap::decode(cancelled[0]).expect("an entry");
        assert_eq!(one.get(c::NODE), Some(2u32.to_le_bytes().as_slice()));
        let mut wide = TlvMap::new();
        put_acted(&mut wide, &acted);
        wide.put(c::SPAWNED, encode_list(&[4u64.to_le_bytes().to_vec()]));
        assert!(
            decode_acted(&wide).is_err(),
            "an entry of `spawned` in eight bytes is not a node"
        );
        assert_eq!(decode_acted(&TlvMap::new()), Ok(None));
        let mut bare = TlvMap::new();
        bare.put(c::SPAWNED, encode_list(&[]));
        assert!(
            decode_acted(&bare).is_err(),
            "`from` is missing beside its lists"
        );
        // One of ROW_APPEND's two fields alone is malformed, never "none".
        let mut half = TlvMap::new();
        half.put_u64(c::FIRST_K, 7);
        assert!(decode_appended(&half).is_err(), "`count` is missing");
        half = TlvMap::new();
        half.put(c::COUNT, 3u32.to_le_bytes().to_vec());
        assert!(decode_appended(&half).is_err(), "`first_k` is missing");
        // A cancelled entry that names no reason is malformed.
        let mut no_transition = TlvMap::new();
        no_transition.put_str(c::FROM, "open");
        let mut one = TlvMap::new();
        one.put(c::NODE, 2u32.to_le_bytes().to_vec());
        no_transition.put(c::CANCELLED, encode_list(&[one.encode()]));
        assert!(
            decode_acted(&no_transition).is_err(),
            "an entry of `cancelled` names no reason"
        );
    }
}
