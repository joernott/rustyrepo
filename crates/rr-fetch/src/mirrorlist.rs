//! Mirrorlist and metalink parsing.

/// A mirrorlist is a text file with one base URL per line (`#` comments).
pub fn parse_mirrorlist(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter(|l| l.starts_with("http://") || l.starts_with("https://"))
        .map(|l| if l.ends_with('/') { l.to_string() } else { format!("{l}/") })
        .collect()
}

/// Extracts base URLs from a metalink document listing `repodata/repomd.xml`
/// URLs, ordered by preference (highest first).
pub fn parse_metalink(text: &str) -> Vec<String> {
    let mut out: Vec<(i64, String)> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<url") {
        rest = &rest[start..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[..gt];
        let Some(end) = rest[gt..].find("</url>") else { break };
        let url = rest[gt + 1..gt + end].trim().to_string();
        rest = &rest[gt + end..];
        let pref = attr(tag, "preference").and_then(|p| p.parse().ok()).unwrap_or(0);
        let proto = attr(tag, "protocol").unwrap_or_default();
        if !(proto == "http" || proto == "https" || url.starts_with("http")) {
            continue;
        }
        if let Some(base) = url.strip_suffix("repodata/repomd.xml") {
            out.push((pref, base.to_string()));
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.0));
    out.into_iter().map(|(_, u)| u).collect()
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let pat = format!("{name}=\"");
    let i = tag.find(&pat)? + pat.len();
    let j = tag[i..].find('"')?;
    Some(tag[i..i + j].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrorlist() {
        let l = parse_mirrorlist("# comment\nhttps://a.example/rocky/9/BaseOS/x86_64/os\n\nftp://x\nhttp://b/");
        assert_eq!(l, ["https://a.example/rocky/9/BaseOS/x86_64/os/", "http://b/"]);
    }

    #[test]
    fn metalink() {
        let m = r#"<metalink><files><file name="repomd.xml"><resources>
<url protocol="https" type="https" location="DE" preference="90">https://m1.example/epel/9/x86_64/repodata/repomd.xml</url>
<url protocol="rsync" type="rsync" preference="99">rsync://m2.example/epel/9/x86_64/repodata/repomd.xml</url>
<url protocol="http" type="http" preference="100">http://m3.example/epel/9/x86_64/repodata/repomd.xml</url>
</resources></file></files></metalink>"#;
        assert_eq!(parse_metalink(m), ["http://m3.example/epel/9/x86_64/", "https://m1.example/epel/9/x86_64/"]);
    }
}
