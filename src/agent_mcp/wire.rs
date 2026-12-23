use hbb_common::{message_proto::Message, protobuf::UnknownValueRef};
use rustdesk_agent_mcp::{automation, process};
use serde_json::Value;

pub(super) struct Envelope {
    field: u32,
    limit: usize,
    version: &'static str,
    too_large: &'static str,
    mixed: &'static str,
    wrong_type: &'static str,
    invalid_protocol: &'static str,
}

const UIA: Envelope = Envelope {
    field: automation::WIRE_FIELD,
    limit: automation::MAX_WIRE_BYTES,
    version: automation::WIRE_VERSION,
    too_large: "UIA message exceeds 1 MiB",
    mixed: "UIA envelope cannot contain another message",
    wrong_type: "Invalid UIA wire type",
    invalid_protocol: "Unsupported UIA protocol",
};

pub(super) const PROCESS: Envelope = Envelope {
    field: process::WIRE_FIELD,
    limit: process::MAX_WIRE_BYTES,
    version: process::WIRE_VERSION,
    too_large: "Process message exceeds 1 MiB",
    mixed: "Mixed process message",
    wrong_type: "Invalid process wire type",
    invalid_protocol: "Invalid process protocol or request ID",
};

impl Envelope {
    pub(super) fn encode(&self, value: &Value) -> Result<Message, String> {
        let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        if bytes.len() > self.limit {
            return Err(self.too_large.into());
        }
        let mut msg = Message::new();
        msg.special_fields
            .mut_unknown_fields()
            .add_length_delimited(self.field, bytes);
        Ok(msg)
    }

    pub(super) fn decode(&self, msg: &Message) -> Option<Result<Value, String>> {
        let fields = msg.special_fields.unknown_fields();
        let field = fields.get(self.field)?;
        Some((|| {
            let mut payloads = fields.iter().filter(|(number, _)| {
                matches!(*number, automation::WIRE_FIELD | process::WIRE_FIELD)
            });
            if msg.union.is_some() || payloads.nth(1).is_some() {
                return Err(self.mixed.into());
            }
            let UnknownValueRef::LengthDelimited(bytes) = field else {
                return Err(self.wrong_type.into());
            };
            if bytes.len() > self.limit {
                return Err(self.too_large.into());
            }
            let value: Value = serde_json::from_slice(bytes).map_err(|e| {
                if self.field == automation::WIRE_FIELD {
                    "Invalid UIA JSON".to_owned()
                } else {
                    e.to_string()
                }
            })?;
            if value["protocol"] != self.version
                || (self.field == process::WIRE_FIELD
                    && !value["id"]
                        .as_str()
                        .is_some_and(|id| (1..=64).contains(&id.len())))
            {
                return Err(self.invalid_protocol.into());
            }
            Ok(value)
        })())
    }
}

pub(super) fn encode(value: &Value) -> Result<Message, String> {
    UIA.encode(value)
}

pub(super) fn decode(msg: &Message) -> Option<Result<Value, String>> {
    UIA.decode(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::protobuf::Message as _;
    use serde_json::json;
    #[test]
    fn round_trip_without_changing_upstream_protocol() {
        let value = json!({"protocol":automation::WIRE_VERSION,"id":"test","operation":"tree"});
        let encoded = encode(&value).unwrap().write_to_bytes().unwrap();
        let parsed = Message::parse_from_bytes(&encoded).unwrap();
        assert!(parsed.union.is_none());
        assert_eq!(decode(&parsed).unwrap().unwrap(), value);
        assert!(decode(&Message::new()).is_none());
        let mut mixed = encode(&value).unwrap();
        mixed.set_key_event(Default::default());
        assert!(decode(&mixed).unwrap().is_err());
    }

    #[test]
    fn reject_multiple_mcp_payloads_but_allow_unrelated_extensions() {
        for envelope in [UIA, PROCESS] {
            let value = json!({"protocol":envelope.version,"id":"one"});
            let mut original = envelope.encode(&value).unwrap();
            original
                .special_fields
                .mut_unknown_fields()
                .add_varint(60000, 1);
            assert_eq!(envelope.decode(&original).unwrap().unwrap(), value);
            for extra in [UIA, PROCESS] {
                let mut mixed = original.clone();
                let bytes =
                    serde_json::to_vec(&json!({"protocol":extra.version,"id":"two"})).unwrap();
                mixed
                    .special_fields
                    .mut_unknown_fields()
                    .add_length_delimited(extra.field, bytes);
                let parsed = Message::parse_from_bytes(&mixed.write_to_bytes().unwrap()).unwrap();
                assert!(envelope.decode(&parsed).unwrap().is_err());
            }
        }
    }

    #[test]
    fn extension_fields_versions_and_request_ids_are_independent() {
        let request = json!({"protocol":process::WIRE_VERSION,"id":"a".repeat(64),"receipts":true});
        let bytes = PROCESS.encode(&request).unwrap().write_to_bytes().unwrap();
        let mut parsed = Message::parse_from_bytes(&bytes).unwrap();
        assert!(decode(&parsed).is_none());
        assert_eq!(PROCESS.decode(&parsed).unwrap().unwrap(), request);
        parsed.set_key_event(Default::default());
        assert!(PROCESS.decode(&parsed).unwrap().is_err());
        for id in ["".to_owned(), "x".repeat(65)] {
            let msg = PROCESS
                .encode(&json!({"protocol":process::WIRE_VERSION,"id":id}))
                .unwrap();
            assert!(PROCESS.decode(&msg).unwrap().is_err());
        }
        for envelope in [UIA, PROCESS] {
            let wrong = envelope
                .encode(&json!({"protocol":"unknown","id":"x"}))
                .unwrap();
            assert!(envelope.decode(&wrong).unwrap().is_err());
            let mut bad = Message::new();
            bad.special_fields
                .mut_unknown_fields()
                .add_varint(envelope.field, 42);
            assert!(envelope.decode(&bad).unwrap().is_err());
            assert!(envelope.encode(&json!("x".repeat(envelope.limit))).is_err());
            let mut oversized = Message::new();
            oversized
                .special_fields
                .mut_unknown_fields()
                .add_length_delimited(envelope.field, vec![0; envelope.limit + 1]);
            assert!(envelope.decode(&oversized).unwrap().is_err());
        }
    }
}
