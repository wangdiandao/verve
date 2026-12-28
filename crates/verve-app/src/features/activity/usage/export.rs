//! Export the same retained rows that the user reviewed.
use super::{HistorySheet, UsageBucket, UsagePeriod};
use gpui::{
    Context, Div, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, Window,
    div, px,
};
use gpui_material::{Button, Text};
use rust_i18n::t;
use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Write as _},
    path::{Path, PathBuf},
};
use verve_ui_kit::{SheetBody, SheetFooter, format_unix_datetime};

fn csv(period: UsagePeriod, rows: &[UsageBucket]) -> String {
    let period = match period {
        UsagePeriod::Hour => "hour",
        UsagePeriod::Day => "day",
    };
    let mut text = String::from("start_unix_secs,period,upload_bytes,download_bytes,gaps\r\n");
    for row in rows {
        write!(
            text,
            "{},{period},{},{},{}\r\n",
            row.start_unix_secs, row.upload_bytes, row.download_bytes, row.gaps
        )
        .expect("writing to a String cannot fail");
    }
    text
}

fn save(mut path: PathBuf, contents: &str) -> io::Result<()> {
    if path
        .extension()
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("csv"))
    {
        path.as_mut_os_string().push(".csv");
    }
    let mut file = File::create_new(&path)?;
    let result = file
        .write_all(contents.as_bytes())
        .and_then(|_| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    result
}

impl HistorySheet {
    fn save_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(history) = &self.history else { return };
        let rows = &history.buckets;
        if self.busy || !self.preview || rows.is_empty() {
            return;
        }
        let name = match self.period {
            UsagePeriod::Hour => "verve-hourly.csv",
            UsagePeriod::Day => "verve-daily.csv",
        };
        let contents = csv(self.period, rows);
        self.busy = true;
        cx.notify();
        let picker = cx.prompt_for_new_path(Path::new(""), Some(name));
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let outcome = match picker.await {
                    Ok(Ok(Some(path))) => Some(
                        cx.background_executor()
                            .spawn(async move { save(path, &contents) })
                            .await,
                    ),
                    Ok(Ok(None)) => None,
                    _ => Some(Err(io::Error::other("save dialog unavailable"))),
                };
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        match outcome {
                            Some(Ok(())) => {
                                this.preview = false;
                                this.commands
                                    .notify_info(t!("activity.usage.saved").into_owned());
                            }
                            Some(Err(err)) => {
                                let message = if err.kind() == io::ErrorKind::AlreadyExists {
                                    t!("activity.usage.exists")
                                } else {
                                    t!("activity.usage.failed")
                                };
                                this.commands.notify_error(message.into_owned());
                            }
                            None => {}
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
    }

    pub(super) fn render_preview(&self, rows: &[UsageBucket], cx: &Context<Self>) -> Div {
        let label = match self.period {
            UsagePeriod::Hour => t!("activity.usage.hour"),
            UsagePeriod::Day => t!("activity.usage.day"),
        };
        let mut body = SheetBody::new().child(Text::title_medium(format!(
            "CSV · {label} · {}",
            t!("activity.usage.bytes")
        )));
        for row in rows {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(Text::title_small(format_unix_datetime(row.start_unix_secs)))
                            .child(Text::body_medium(format!(
                                "{}  {}",
                                t!("activity.usage.gap"),
                                row.gaps
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_between()
                            .gap(px(8.))
                            .child(Text::body_medium(format!("↑ {}", row.upload_bytes)))
                            .child(Text::body_medium(format!("↓ {}", row.download_bytes))),
                    ),
            );
        }
        let cancel = cx.weak_entity();
        let save = cx.weak_entity();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("usage-csv")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                SheetFooter::new()
                    .child(
                        Button::tonal("usage-cancel", t!("common.cancel").into_owned())
                            .disabled(self.busy)
                            .on_activate(move |_, cx| {
                                let _ = cancel.update(cx, |this, cx| {
                                    this.preview = false;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::filled("usage-save", t!("activity.usage.save").into_owned())
                            .loading(self.busy)
                            .disabled(self.busy)
                            .on_activate(move |window, cx| {
                                let _ = save.update(cx, |this, cx| this.save_preview(window, cx));
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_preserves_exact_bytes_period_and_gaps() {
        let row = UsageBucket {
            start_unix_secs: 86400,
            upload_bytes: u64::MAX,
            download_bytes: 0,
            gaps: 2,
        };
        let hourly = csv(UsagePeriod::Hour, &[row]);
        assert_eq!(
            hourly,
            "start_unix_secs,period,upload_bytes,download_bytes,gaps\r\n86400,hour,18446744073709551615,0,2\r\n"
        );
        assert_eq!(
            csv(UsagePeriod::Day, &[row]),
            hourly.replace(",hour,", ",day,")
        );
    }

    #[test]
    fn csv_appends_extension_without_replacing_existing_data() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("usage");
        save(path.clone(), "first").unwrap();
        let csv = path.with_extension("csv");
        assert_eq!(
            save(csv.clone(), "other").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(csv).unwrap(), "first");
        assert!(!path.exists());
    }
}
