//! Parsing of Figma file URLs (or bare file keys) into a file key and optional node id.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FigmaRef {
    pub file_key: String,
    /// Node id in API form (`1:2`), taken from the `node-id` query parameter.
    pub node_id: Option<String>,
}

/// Accepts `https://www.figma.com/design/<key>/<name>?node-id=1-2`,
/// `/file/<key>`, `/proto/<key>`, branch URLs (`/design/<key>/branch/<branch_key>/...`)
/// or a bare file key.
pub fn parse(input: &str) -> Option<FigmaRef> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if !s.contains('/') {
        return is_key(s).then(|| FigmaRef {
            file_key: s.to_owned(),
            node_id: None,
        });
    }

    let (path, query) = match s.split_once('?') {
        Some((p, q)) => (p, Some(q.split('#').next().unwrap_or(q))),
        None => (s.split('#').next().unwrap_or(s), None),
    };
    let segments: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let pos = segments
        .iter()
        .position(|p| matches!(*p, "file" | "design" | "proto"))?;
    let mut key = *segments.get(pos + 1)?;
    if segments.get(pos + 2) == Some(&"branch")
        && let Some(branch) = segments.get(pos + 3)
    {
        key = branch;
    }
    if !is_key(key) {
        return None;
    }

    let node_id = query.and_then(|q| {
        q.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "node-id").then(|| decode_node_id(v))
        })
    });

    Some(FigmaRef {
        file_key: key.to_owned(),
        node_id,
    })
}

fn is_key(k: &str) -> bool {
    k.len() >= 10 && k.chars().all(|c| c.is_ascii_alphanumeric())
}

/// URLs carry node ids as `1-2` or `1%3A2`; the API uses `1:2`.
fn decode_node_id(v: &str) -> String {
    v.replace("%3A", ":").replace("%3a", ":").replace('-', ":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_design_url_with_node() {
        let r = parse("https://www.figma.com/design/AbCdEf1234567890/My-File?node-id=12-345&t=x")
            .unwrap();
        assert_eq!(r.file_key, "AbCdEf1234567890");
        assert_eq!(r.node_id.as_deref(), Some("12:345"));
    }

    #[test]
    fn parses_legacy_file_url_and_encoded_node() {
        let r = parse("https://figma.com/file/AbCdEf1234567890/Name?node-id=1%3A2").unwrap();
        assert_eq!(r.file_key, "AbCdEf1234567890");
        assert_eq!(r.node_id.as_deref(), Some("1:2"));
    }

    #[test]
    fn prefers_branch_key() {
        let r = parse("https://www.figma.com/design/AbCdEf1234567890/branch/BrAnCh12345678/Name")
            .unwrap();
        assert_eq!(r.file_key, "BrAnCh12345678");
    }

    #[test]
    fn accepts_bare_key_and_rejects_junk() {
        assert_eq!(
            parse("  AbCdEf1234567890 ").unwrap().file_key,
            "AbCdEf1234567890"
        );
        assert!(parse("https://example.com/foo").is_none());
        assert!(parse("short").is_none());
        assert!(parse("").is_none());
    }
}
