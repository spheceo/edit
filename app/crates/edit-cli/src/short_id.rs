//! Short project ids (short_id.ts): five lowercase base32 letters of the SHA-256 of a project's id, the same on
//! every machine, so `edit project k3x` works anywhere. Anything that takes a project accepts its full id, its short
//! id, a unique prefix of either of three letters or more, or a link to it (`…/p/<id>`).

use sha2::{Digest, Sha256};

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// The project's short id: the first 25 bits of SHA-256(id), as five base32 letters.
pub fn short_id(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let bits = digest
        .iter()
        .take(4)
        .fold(0_u32, |bits, byte| (bits << 8) | u32::from(*byte));
    (0..5)
        .map(|at| {
            let index = (bits >> (27 - at * 5)) & 31;
            ALPHABET
                .get(index as usize)
                .map_or('a', |one| char::from(*one))
        })
        .collect()
}

/// The project id a link names (`http://127.0.0.1:7700/p/<id>`, or `/p/<id>`), or None.
pub fn id_of_link(text: &str) -> Option<String> {
    let mut search = 0;
    while let Some(found) = text.get(search..).and_then(|rest| rest.find("p/")) {
        let at = search + found;
        let starts = at == 0 || text.get(..at).is_some_and(|before| before.ends_with('/'));
        if starts {
            let rest = text.get(at + 2..).unwrap_or("");
            let end = rest
                .find(|one: char| one == '/' || one == '?' || one == '#' || one.is_whitespace())
                .unwrap_or(rest.len());
            let id = rest.get(..end).unwrap_or("");
            if !id.is_empty() {
                return Some(percent_decode(id));
            }
        }
        search = at + 2;
    }
    None
}

/// `decodeURIComponent`, keeping what isn't a valid escape as it is.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let hex = bytes
                .get(at + 1..at + 3)
                .and_then(|pair| std::str::from_utf8(pair).ok())
                .and_then(|pair| u8::from_str_radix(pair, 16).ok());
            if let Some(value) = hex {
                out.push(value);
                at += 3;
                continue;
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// `encodeURIComponent`.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The ids `query` names among `ids`: the one whose full id or short id it is (or a link's), else every one whose id
/// or short id starts with it (three letters or more). Empty when none does; more than one is ambiguous.
pub fn match_projects<'a>(query: &str, ids: &[&'a str]) -> Vec<&'a str> {
    let linked = id_of_link(query);
    let wanted = linked.as_deref().unwrap_or(query).trim();
    if wanted.is_empty() {
        return Vec::new();
    }
    let exact: Vec<&str> = ids.iter().copied().filter(|id| *id == wanted).collect();
    if !exact.is_empty() {
        return exact;
    }
    let lower = wanted.to_lowercase();
    let short: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| short_id(id) == lower)
        .collect();
    if !short.is_empty() {
        return short;
    }
    if wanted.chars().count() < 3 {
        return Vec::new();
    }
    ids.iter()
        .copied()
        .filter(|id| id.starts_with(wanted) || short_id(id).starts_with(&lower))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_are_five_base32_letters() {
        let short = short_id("p1794436996566-38");
        assert_eq!(short.len(), 5);
        assert!(short.chars().all(|one| ALPHABET.contains(&(one as u8))));
        assert_eq!(short, short_id("p1794436996566-38"));
    }

    #[test]
    fn matches_links_ids_and_prefixes() {
        let ids = ["p1-1", "p2-2", "p22-3"];
        assert_eq!(
            match_projects("http://127.0.0.1:7700/p/p2-2?x=1", &ids),
            vec!["p2-2"]
        );
        assert_eq!(match_projects("p2-2", &ids), vec!["p2-2"]);
        assert_eq!(match_projects(&short_id("p1-1"), &ids), vec!["p1-1"]);
        assert_eq!(match_projects("p2", &ids), Vec::<&str>::new());
        assert_eq!(match_projects("p22", &ids), vec!["p22-3"]);
        assert_eq!(encode("a b/ü"), "a%20b%2F%C3%BC");
    }
}
