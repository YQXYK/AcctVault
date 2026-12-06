use crate::vault::Entry;

pub fn render_entry(entry: &Entry) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", sanitize_heading(&entry.platform)));
    out.push_str(&format!("- 平台: {}\n", entry.platform));
    out.push_str(&format!("- 网址: {}\n", entry.url));
    out.push_str(&format!("- 账号: {}\n", entry.username));
    out.push_str(&format!("- 密码: {}\n", entry.password));
    if !entry.note.is_empty() {
        out.push_str(&format!("- 备注: {}\n", entry.note));
    }
    if !entry.tags.is_empty() {
        out.push_str(&format!("- 标签: {}\n", entry.tags.join(", ")));
    }
    out.push_str(&format!("- 创建时间: {}\n", entry.created_at));
    out.push_str(&format!("- 更新时间: {}\n", entry.updated_at));
    out
}

pub fn render_all(entries: &[Entry]) -> String {
    let mut out = String::from("# 账户清单\n\n");
    for entry in entries {
        out.push_str("---\n\n");
        out.push_str(&render_entry(entry));
        out.push('\n');
    }
    out
}

fn sanitize_heading(value: &str) -> String {
    value
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_fields() {
        let entry = Entry::new(
            "GitHub".into(),
            "https://github.com".into(),
            "alice@example.com".into(),
            "hunter2".into(),
        );
        let md = render_entry(&entry);
        assert!(md.contains("- 平台: GitHub"));
        assert!(md.contains("- 账号: alice@example.com"));
        assert!(md.contains("- 网址: https://github.com"));
    }
}
