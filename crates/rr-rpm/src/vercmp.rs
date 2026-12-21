//! RPM version comparison (`rpmvercmp`) and simple name globs.

use std::cmp::Ordering;

/// Compares two version or release strings like rpm does.
pub fn rpmvercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        // Skip separators, but tilde and caret are significant.
        while let Some(&c) = a.first() {
            if c.is_ascii_alphanumeric() || c == b'~' || c == b'^' {
                break;
            }
            a = &a[1..];
        }
        while let Some(&c) = b.first() {
            if c.is_ascii_alphanumeric() || c == b'~' || c == b'^' {
                break;
            }
            b = &b[1..];
        }
        // Tilde sorts before everything, even the end of the string.
        match (a.first() == Some(&b'~'), b.first() == Some(&b'~')) {
            (true, true) => {
                a = &a[1..];
                b = &b[1..];
                continue;
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        // Caret sorts after the end of the string, but before anything else.
        match (a.first() == Some(&b'^'), b.first() == Some(&b'^')) {
            (true, true) => {
                a = &a[1..];
                b = &b[1..];
                continue;
            }
            (true, false) => return if b.is_empty() { Ordering::Greater } else { Ordering::Less },
            (false, true) => return if a.is_empty() { Ordering::Less } else { Ordering::Greater },
            _ => {}
        }
        if a.is_empty() || b.is_empty() {
            break;
        }
        let numeric = a[0].is_ascii_digit();
        let seg = |s: &[u8]| {
            s.iter().take_while(|c| if numeric { c.is_ascii_digit() } else { c.is_ascii_alphabetic() }).count()
        };
        let (la, lb) = (seg(a), seg(b));
        let (sa, sb) = (&a[..la], &b[..lb]);
        if lb == 0 {
            // Different segment types: numeric is newer.
            return if numeric { Ordering::Greater } else { Ordering::Less };
        }
        let ord = if numeric {
            let ta = trim_zeros(sa);
            let tb = trim_zeros(sb);
            ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
        } else {
            sa.cmp(sb)
        };
        if ord != Ordering::Equal {
            return ord;
        }
        a = &a[la..];
        b = &b[lb..];
    }
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        _ => Ordering::Greater,
    }
}

fn trim_zeros(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|&&c| c == b'0').count();
    &s[n..]
}

/// Compares (epoch, version, release).
pub fn evr_cmp(a: (&str, &str, &str), b: (&str, &str, &str)) -> Ordering {
    let ea: u64 = a.0.parse().unwrap_or(0);
    let eb: u64 = b.0.parse().unwrap_or(0);
    ea.cmp(&eb).then_with(|| rpmvercmp(a.1, b.1)).then_with(|| rpmvercmp(a.2, b.2))
}

/// Shell-style glob with `*`, `?` and `[...]` classes.
///
/// Backtracks only to the last `*` (O(pattern × text)); recursion over
/// every `*` was exponential (found by fuzzing).
pub fn glob_match(pattern: &str, s: &str) -> bool {
    let (p, s) = (pattern.as_bytes(), s.as_bytes());
    let (mut pi, mut si) = (0, 0);
    // Pattern position after the last `*` and the text position it matched up to.
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() {
            if p[pi] == b'*' {
                star = Some((pi + 1, si));
                pi += 1;
                continue;
            }
            if let Some(len) = single(&p[pi..], s[si]) {
                pi += len;
                si += 1;
                continue;
            }
        }
        match star {
            Some((sp, ss)) => {
                pi = sp;
                si = ss + 1;
                star = Some((sp, ss + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// Does the first pattern token (`?`, `[...]` or a literal) match `c`?
/// Returns the token's length.
fn single(p: &[u8], c: u8) -> Option<usize> {
    match p[0] {
        b'?' => Some(1),
        b'[' => {
            let Some(end) = p.iter().skip(1).position(|&c| c == b']').map(|i| i + 1) else {
                return (c == b'[').then_some(1);
            };
            let mut class = &p[1..end];
            let negate = matches!(class.first(), Some(b'!' | b'^'));
            if negate {
                class = &class[1..];
            }
            let mut hit = false;
            let mut i = 0;
            while i < class.len() {
                if i + 2 < class.len() && class[i + 1] == b'-' {
                    hit |= class[i] <= c && c <= class[i + 2];
                    i += 3;
                } else {
                    hit |= class[i] == c;
                    i += 1;
                }
            }
            (hit != negate).then_some(end + 1)
        }
        l => (l == c).then_some(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;

    #[test]
    fn vercmp_matches_rpm() {
        // Cases from rpm's own test suite (rpmvercmp.at).
        let cases = [
            ("1.0", "1.0", Equal),
            ("1.0", "2.0", Less),
            ("2.0.1", "2.0", Greater),
            ("2.0.1a", "2.0.1", Greater),
            ("5.5p1", "5.5p2", Less),
            ("5.5p10", "5.5p1", Greater),
            ("10xyz", "10.1xyz", Less),
            ("xyz10", "xyz10.1", Less),
            ("xyz.4", "8", Less),
            ("xyz.4", "2", Less),
            ("5.5p2", "5.6p1", Less),
            ("5.6p1", "6.5p1", Less),
            ("6.0.rc1", "6.0", Greater),
            ("10b2", "10a1", Greater),
            ("1.0aa", "1.0a", Greater),
            ("10.0001", "10.1", Equal),
            ("10.0001", "10.0039", Less),
            ("4.999.9", "5.0", Less),
            ("20101121", "20101122", Less),
            ("2_0", "2_0", Equal),
            ("2.0", "2_0", Equal),
            ("a", "a", Equal),
            ("a+", "a_", Equal),
            ("+", "_", Equal),
            ("1.0~rc1", "1.0", Less),
            ("1.0~rc1", "1.0~rc2", Less),
            ("1.0~rc1~git123", "1.0~rc1", Less),
            ("1.0^", "1.0", Greater),
            ("1.0^git1", "1.0", Greater),
            ("1.0^git1", "1.01", Less),
            ("1.0^git1", "1.0^git2", Less),
            ("1.0^git1~pre", "1.0^git1", Less),
            ("1.0~rc1^git1", "1.0~rc1", Greater),
            ("1.0^git1", "1.0~rc1", Greater),
        ];
        for (a, b, want) in cases {
            assert_eq!(rpmvercmp(a, b), want, "{a} vs {b}");
            assert_eq!(rpmvercmp(b, a), want.reverse(), "{b} vs {a}");
        }
        assert_eq!(evr_cmp(("1", "1.0", "1"), ("0", "9.0", "1")), Greater);
        assert_eq!(evr_cmp(("", "1.0", "2.el9"), ("0", "1.0", "10.el9")), Less);
    }

    /// 3000 random pairs compared by librpm 4.20 (`rpm.labelCompare`),
    /// generated by a script with a fixed seed.
    #[test]
    fn vercmp_matches_librpm_samples() {
        let cases = std::fs::read_to_string(rr_testkit::fixture("rpmvercmp-cases.tsv")).unwrap();
        let mut n = 0;
        for line in cases.lines() {
            let mut f = line.split('\t');
            let (a, b, want) = (f.next().unwrap(), f.next().unwrap(), f.next().unwrap());
            let want = match want {
                "-1" => Less,
                "0" => Equal,
                _ => Greater,
            };
            assert_eq!(rpmvercmp(a, b), want, "{a:?} vs {b:?}");
            n += 1;
        }
        assert_eq!(n, 3000);
    }

    #[test]
    fn globs() {
        assert!(glob_match("kernel*", "kernel-core"));
        assert!(!glob_match("kernel*", "xkernel"));
        assert!(glob_match("*-devel", "foo-devel"));
        assert!(glob_match("python3.1?", "python3.11"));
        assert!(glob_match("lib[a-c]x", "libbx"));
        assert!(!glob_match("lib[!a-c]x", "libbx"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXbYbZc"));
        assert!(!glob_match("a*b*c", "aXbYbZ"));
        assert!(glob_match("*[0-9]", "foo7"));
        assert!(glob_match("[x", "[x"));
        assert!(glob_match("**a**", "bab"));
        assert!(!glob_match("?", ""));
        // Many stars against a near miss: linear, not exponential (fuzzing).
        let t = std::time::Instant::now();
        assert!(!glob_match(&"*a".repeat(40), &"a".repeat(39)));
        assert!(!glob_match(&format!("{}b", "*".repeat(30)), &"a".repeat(5000)));
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
    }
}
