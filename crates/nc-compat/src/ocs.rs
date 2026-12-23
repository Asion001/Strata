//! The OCS envelope: `{ocs: {meta, data}}`, as JSON or XML.

use serde_json::{Value, json};

use crate::xml::escape_into;

/// `/ocs/v1.php` or `/ocs/v2.php`. They differ in how success and errors
/// are numbered: v1 always answers HTTP 200 (but for a missing sign-in)
/// with codes of its own, v2 uses the HTTP status for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V1,
    V2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Unauthorized,
    Forbidden,
    NotFound,
    Error,
}

impl Status {
    /// The HTTP status, and the envelope's own code.
    pub fn codes(self, v: Version) -> (u16, u16) {
        match (self, v) {
            (Status::Ok, Version::V1) => (200, 100),
            (Status::Ok, Version::V2) => (200, 200),
            (Status::Unauthorized, _) => (401, 997),
            (Status::Forbidden, Version::V1) => (200, 403),
            (Status::Forbidden, Version::V2) => (403, 403),
            (Status::NotFound, Version::V1) => (200, 998),
            (Status::NotFound, Version::V2) => (404, 404),
            (Status::Error, Version::V1) => (200, 996),
            (Status::Error, Version::V2) => (500, 500),
        }
    }
}

/// The body of an OCS answer.
pub fn body(v: Version, status: Status, message: &str, data: Value, as_json: bool) -> String {
    let word = if status == Status::Ok {
        "ok"
    } else {
        "failure"
    };
    let doc = json!({ "ocs": {
        "meta": { "status": word, "statuscode": status.codes(v).1, "message": message },
        "data": data,
    } });
    if as_json {
        return doc.to_string();
    }
    let mut out = String::from("<?xml version=\"1.0\"?>\n");
    element(&mut out, "ocs", &doc["ocs"]);
    out.push('\n');
    out
}

fn element(out: &mut String, name: &str, v: &Value) {
    out.push('<');
    out.push_str(name);
    out.push('>');
    match v {
        Value::Null => {}
        Value::Bool(b) => out.push(if *b { '1' } else { '0' }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => escape_into(out, s),
        Value::Array(a) => a.iter().for_each(|x| element(out, "element", x)),
        // (Keys are this crate's callers' own names, never user text.)
        Value::Object(o) => o.iter().for_each(|(k, x)| element(out, k, x)),
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes() {
        let data =
            json!({ "id": "a&b", "n": 3, "on": true, "off": false, "none": null, "l": ["x", "y"] });
        let j: Value =
            serde_json::from_str(&body(Version::V2, Status::Ok, "OK", data.clone(), true)).unwrap();
        assert_eq!(j["ocs"]["meta"]["statuscode"], 200);
        assert_eq!(j["ocs"]["data"], data);
        let x = body(Version::V1, Status::Ok, "OK", data, false);
        assert!(x.contains("<statuscode>100</statuscode>"), "{x}");
        assert!(x.contains("<id>a&amp;b</id>"), "{x}");
        assert!(
            x.contains("<l><element>x</element><element>y</element></l>"),
            "{x}"
        );
        assert!(
            x.contains("<on>1</on>") && x.contains("<off>0</off>"),
            "{x}"
        );
        let x = body(Version::V1, Status::NotFound, "no", Value::Null, false);
        assert!(
            x.contains("<status>failure</status>") && x.contains("998"),
            "{x}"
        );
    }

    #[test]
    fn codes() {
        assert_eq!(Status::NotFound.codes(Version::V2), (404, 404));
        assert_eq!(Status::Unauthorized.codes(Version::V1), (401, 997));
        assert_eq!(Status::Error.codes(Version::V1), (200, 996));
        assert_eq!(Status::Error.codes(Version::V2), (500, 500));
    }
}
