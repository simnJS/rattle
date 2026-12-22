//! Constant-time compare. The one function a crypto library gets wrong
//! most often: `a[i] == b[i]` over a secret is a timing leak, because the
//! first differing byte ends the loop early.
//!
//! Status: plain Rust, tested. Its result is proved: the text between the marks
//! `BEGIN ct/src/ct.rt` and `END ct/src/ct.rt` is that of `ct/src/ct.rt`
//! without its contract, which Rattle proves: `eq(a, b)` is true if and only if
//! `a` and `b` have the same length and the same bytes. That it takes the same
//! time whatever the bytes is not proved: nothing checks it by machine, and the
//! compiler may turn the mask into a branch.

// BEGIN ct/src/ct.rt, without its clauses. The test `proved::text_is_that_of_ct_rt` checks it.
/// Constant-time equality. Returns true iff `a` and `b` are equal, without
/// branching on the contents of either.
///
/// The accumulator is a `u8` that ORs the per-byte difference; a single
/// differing byte makes it non-zero, and the final comparison is against
/// zero — one branch, on data the attacker does not control.
pub fn eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        // Length is public (it is not the secret), so early-exit here is fine.
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
// END ct/src/ct.rt

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_slices() {
        assert!(eq(b"secret", b"secret"));
        assert!(eq(b"", b""));
    }

    #[test]
    fn differing_slices() {
        assert!(!eq(b"secret", b"secreT"));
        assert!(!eq(b"secret", b"secrets")); // length differs
        assert!(!eq(b"", b"x"));
    }

    #[test]
    fn first_byte_differs() {
        // The classic timing-leak case: only the first byte differs, so an
        // early-exit compare returns in one step. The OR-accumulator still
        // scans every byte.
        assert!(!eq(b"\x01aaaa", b"\x02aaaa"));
    }
}

/// The test that ties the rustc text of `eq` to the proved one. It is not in `mod tests`, which
/// `stack/controls.py` reads for the failures that a planted bug causes.
#[cfg(test)]
mod proved {
    /// `ct/src/ct.rt` without what rustc can't read or reads elsewhere: its header (inner attributes,
    /// comments but not doc comments, and blank lines), and each `requires` or `ensures` clause, to
    /// the line where its braces close. A signature whose clauses go takes back the `{` that followed
    /// them.
    fn without_clauses(rt: &str) -> Vec<String> {
        let header = |l: &str| {
            l.starts_with("#![") || (l.starts_with("//") && !l.starts_with("///")) || l.trim().is_empty()
        };
        let mut out: Vec<String> = Vec::new();
        let mut depth = 0i64;
        let mut after_clause = false;
        for line in rt.lines().skip_while(|l| header(l)) {
            let text = line.trim_start();
            let braces = line.matches('{').count() as i64 - line.matches('}').count() as i64;
            if depth > 0 {
                depth += braces;
                after_clause = depth == 0;
            } else if text.starts_with("requires ") || text.starts_with("ensures ") {
                depth = braces;
                after_clause = depth == 0;
            } else if after_clause && text == "{" {
                out.last_mut().expect("a signature before its clauses").push_str(" {");
                after_clause = false;
            } else {
                out.push(line.to_string());
                after_clause = false;
            }
        }
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out
    }

    #[test]
    fn text_is_that_of_ct_rt() {
        let here = include_str!("ct.rs");
        let begin = here.lines().position(|l| l.starts_with("// BEGIN ct/src/ct.rt")).expect("the mark BEGIN");
        let end = here.lines().position(|l| l == "// END ct/src/ct.rt").expect("the mark END");
        let between: Vec<String> = here.lines().skip(begin + 1).take(end - begin - 1).map(String::from).collect();
        let proved = without_clauses(include_str!("../ct/src/ct.rt"));
        for (i, (a, b)) in between.iter().zip(&proved).enumerate() {
            assert_eq!(a, b, "line {} after the mark BEGIN differs from ct/src/ct.rt", i + 1);
        }
        assert_eq!(between.len(), proved.len(), "ct.rs and ct/src/ct.rt have different lengths");
    }
}
