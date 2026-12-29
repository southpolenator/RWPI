//! Copy and export use a snapshot of visible columns in displayed order.
use super::{tr, Col, FilesView, HashSet, ListColumn, ListTable, Row, RowKey};
use gpui::{ClipboardItem, Context};

fn field(value: &str, csv: bool) -> String {
    if !csv {
        return value.replace(['\t', '\r', '\n'], " ");
    }
    // Paths, processes and application names can contain spreadsheet formulas.
    let guard = if value.trim_start().starts_with(['=', '+', '-', '@']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", value.replace('"', "\"\""))
}

fn serialize<'a>(columns: &[Col], rows: impl Iterator<Item = &'a Row>, csv: bool) -> String {
    let separator = if csv { "," } else { "\t" };
    let mut out = columns
        .iter()
        .map(|c| field(c.label(), csv))
        .collect::<Vec<_>>()
        .join(separator);
    for row in rows {
        out.push_str("\r\n");
        for (i, col) in columns.iter().enumerate() {
            if i > 0 {
                out.push_str(separator);
            }
            out.push_str(&field(&col.text(row), csv));
        }
    }
    out
}

// Export each contribution once. Expanded groups export their detail rows,
// unless the user explicitly selected the summary.
pub(super) fn listed(table: &ListTable<Col>, selected: &HashSet<RowKey>, csv: bool) -> String {
    let rows = table.listed().filter(|row| {
        if selected.is_empty() {
            return !row.summary().is_some_and(|s| s.expanded);
        }
        selected.contains(&row.identity())
            && !(row.is_child() && selected.contains(&RowKey::Path(row.path_key())))
    });
    serialize(table.columns(), rows, csv)
}

impl FilesView {
    pub(super) fn output(&self, clicked: Option<&Row>, csv: bool, cx: &mut Context<Self>) {
        let table = self.table.read(cx).delegate();
        let text = if let Some(row) = clicked.filter(|row| !self.selected.contains(&row.identity()))
        {
            serialize(table.columns(), std::iter::once(row), csv)
        } else {
            listed(table, &self.selected, csv)
        };
        if !csv {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return;
        }
        let dir = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let choice = cx.prompt_for_new_path(&dir, Some("RWPI.csv"));
        cx.spawn(async move |this, cx| {
            let result: anyhow::Result<()> = async {
                let Some(path) = choice.await?? else {
                    return Ok(());
                };
                cx.background_executor()
                    .spawn(async move { std::fs::write(path, format!("\u{feff}{text}\r\n")) })
                    .await?;
                Ok(())
            }
            .await;
            let _ = this.update(cx, |view, cx| {
                view.export_error = result
                    .err()
                    .map(|e| tr::action_failed(tr::export_rows(), e));
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escape_spreadsheet_fields_and_preserve_selection_order() {
        assert_eq!(field("=1+2", true), "\"'=1+2\"");
        assert_eq!(field("a,\"b\"", true), "\"a,\"\"b\"\"\"");
        assert_eq!(field("a\tb", false), "a b");
        let rows = [3, 2].map(|pid| Row {
            branch: Default::default(),
            pid,
            owner: None,
            original: None,
            path: "a,b".into(),
            stats: Default::default(),
            pending: None,
            span: None,
        });
        let text = serialize(&[Col::Pid, Col::Path], rows.iter(), true);
        assert!(text.ends_with("\r\n\"3\",\"a,b\"\r\n\"2\",\"a,b\""));
    }
}
