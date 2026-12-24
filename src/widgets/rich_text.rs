//! Styled rich-text document viewer with clickable links (`RichText`).

use super::*;

/// Maximum spans kept in a `RichText` widget (guards against unbounded memory growth in callers).
const MAX_RICH_SPANS: usize = 200_000;

fn normalize_spans(spans: &[TextSpan], limit: usize) -> Vec<TextSpan> {
    spans
        .iter()
        .filter(|s| !s.text.is_empty())
        .take(limit)
        .map(|s| TextSpan {
            text: s.text.clone(),
            style: s.style.clone().normalized(),
        })
        .collect()
}

impl RichText {
    /// A scrollable, read-only, selectable formatted text viewer (word-wrapped by default).
    pub fn new(parent: impl Into<WidgetId>) -> RichText {
        make(RichText::from_id, Kind::RichText, parent, |_| {})
    }
    /// Replace the document with `spans`.
    pub fn set_spans(&self, spans: &[TextSpan]) {
        let norm = normalize_spans(spans, MAX_RICH_SPANS);
        core::set(
            self.id(),
            false,
            |n| {
                if let Some(rt) = n.rich_text_mut() {
                    rt.spans = norm.clone();
                }
            },
            Prop::RichSpans(&norm),
        );
    }
    /// Replace the document from a [`RichDoc`] builder.
    pub fn set_doc(&self, doc: &RichDoc) {
        self.set_spans(doc.spans());
    }
    /// Append styled spans incrementally without rebuilding existing content.
    pub fn append_spans(&self, spans: &[TextSpan]) {
        let cur = core::read(self.id(), |n| n.rich_text().map_or(0, |r| r.spans.len()))
            .unwrap_or(0);
        let room = MAX_RICH_SPANS.saturating_sub(cur);
        let norm = normalize_spans(spans, room);
        if norm.is_empty() {
            return;
        }
        core::set(
            self.id(),
            false,
            |n| {
                if let Some(rt) = n.rich_text_mut() {
                    rt.spans.extend(norm.iter().cloned());
                }
            },
            Prop::RichAppend(&norm),
        );
    }
    /// Append one styled text run.
    pub fn append(&self, text: &str, style: TextStyle) {
        if !text.is_empty() {
            self.append_spans(&[TextSpan::styled(text, style)]);
        }
    }
    /// Remove all text and spans.
    pub fn clear(&self) {
        self.set_spans(&[]);
    }
    /// Concatenated plain text of all spans.
    pub fn text(&self) -> String {
        core::read(self.id(), |n| {
            let rt = n.rich_text()?;
            let len: usize = rt.spans.iter().map(|s| s.text.len()).sum();
            let mut out = String::with_capacity(len);
            for s in &rt.spans {
                out.push_str(&s.text);
            }
            Some(out)
        })
        .flatten()
        .unwrap_or_default()
    }
    /// All spans currently in the document.
    pub fn spans(&self) -> Vec<TextSpan> {
        core::read(self.id(), |n| n.rich_text().map(|r| r.spans.clone()))
            .flatten()
            .unwrap_or_default()
    }
    /// Soft-wrap long lines (default `true`); `false` scrolls horizontally instead.
    pub fn set_wrap(&self, v: bool) {
        core::set(
            self.id(),
            false,
            |n| {
                if let Some(rt) = n.rich_text_mut() {
                    rt.wrap = v;
                }
            },
            Prop::Wrap(v),
        );
    }
    /// Whether long lines wrap.
    pub fn wrap(&self) -> bool {
        core::read(self.id(), |n| n.rich_text().is_some_and(|r| r.wrap)).unwrap_or(false)
    }
    /// Scroll to the top of the document.
    pub fn scroll_to_top(&self) {
        core::set(self.id(), false, |_| {}, Prop::ScrollToTop);
    }
    /// Scroll to the end of the document (useful when appending log lines).
    pub fn scroll_to_bottom(&self) {
        core::set(self.id(), false, |_| {}, Prop::ScrollToEnd);
    }
    /// Run `f(target)` when the user clicks a hyperlink span (see [`TextStyle::link`]).
    pub fn on_link(&self, mut f: impl FnMut(&str) + 'static) {
        on(self.id(), Ev::LinkClicked, move |e| {
            if let Event::LinkClicked(url) = e {
                f(url)
            }
        });
    }
}
