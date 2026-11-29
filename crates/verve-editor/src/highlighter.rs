//! Hybrid syntax highlighter and structural code-folding adapter for `gpui-base`.
//!
//! - Small YAML documents (`<= 1,500` lines and `<= 96 KiB`) and JavaScript override scripts
//!   use incremental Tree-sitter parsing with viewport style caching and cursor reuse.
//! - Large YAML documents (`> 1,500` lines or `> 96 KiB`, such as 10,000+ line Mihomo
//!   subscriptions and compiled `active.yaml`) automatically switch to the zero-AST,
//!   O(visible bytes) `fast_yaml` lexer and top-level indent folder, eliminating
//!   AST bloat and background parse stalls.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeSet;
use std::ops::{ControlFlow, Range, RangeInclusive};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use gpui::{Context, HighlightStyle, SharedString, Task, Window};
use gpui_base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit as BaseInputEdit, InputHighlighter,
    InputHighlighterFactory, RopeExt as _,
};
use ropey::{ChunkCursor, LineType, Rope};
use sum_tree::Bias;
use tree_sitter::{
    InputEdit, ParseOptions, Parser, Point, Query, QueryCursor, StreamingIterator, Tree,
};

use crate::fast_yaml::{extract_top_level_yaml_folds, highlight_yaml_range};
use crate::language::EditorLanguage;

/// Byte threshold above which YAML documents switch to large-document mode (`96 KiB`).
pub const LARGE_DOCUMENT_MAX_BYTES: usize = 96 * 1024;

/// Line-count threshold above which YAML documents switch to large-document mode (`1,500` lines).
pub const LARGE_DOCUMENT_MAX_LINES: usize = 1_500;

const SYNC_PARSE_TIMEOUT: Duration = Duration::from_millis(2);
const SYNC_PARSE_MAX_BYTES: usize = 96 * 1024;
const PARSE_DEBOUNCE: Duration = Duration::from_millis(150);
const VIEWPORT_STYLE_CACHE_CAPACITY: usize = 8;

/// Returns `true` when `text` exceeds Verve's large-document thresholds
/// ([`LARGE_DOCUMENT_MAX_BYTES`] or [`LARGE_DOCUMENT_MAX_LINES`]).
pub fn is_large_document(text: &str) -> bool {
    if text.len() > LARGE_DOCUMENT_MAX_BYTES {
        return true;
    }
    let mut lines = 1usize;
    for &b in text.as_bytes() {
        if b == b'\n' {
            lines += 1;
            if lines > LARGE_DOCUMENT_MAX_LINES {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when `rope` exceeds Verve's large-document thresholds
/// ([`LARGE_DOCUMENT_MAX_BYTES`] or [`LARGE_DOCUMENT_MAX_LINES`]).
pub fn is_large_rope(rope: &Rope) -> bool {
    rope.len() > LARGE_DOCUMENT_MAX_BYTES || rope.lines_len() > LARGE_DOCUMENT_MAX_LINES
}

/// Returns a cached `gpui-base` [`InputHighlighterFactory`] backed by Verve's hybrid
/// Tree-sitter + zero-AST large-YAML highlighter.
pub(crate) fn input_highlighter_factory() -> InputHighlighterFactory {
    thread_local! {
        static FACTORY: OnceCell<InputHighlighterFactory> = const { OnceCell::new() };
    }

    FACTORY.with(|cell| {
        cell.get_or_init(|| {
            Rc::new(|language| {
                EditorLanguage::from_name(language).map(|lang| {
                    Box::new(TreeSitterInputHighlighter::new(lang)) as Box<dyn InputHighlighter>
                })
            })
        })
        .clone()
    })
}

/// Answers a tree-sitter byte-read request safely without panicking inside multi-byte UTF-8 chars.
pub(crate) fn parse_input_bytes(text: &Rope, offset: usize) -> &[u8] {
    if offset >= text.len() {
        return &[];
    }
    let (chunk, chunk_byte_ix) = text.chunk(offset);
    &chunk.as_bytes()[offset - chunk_byte_ix..]
}

struct RopeTextProvider<'a>(&'a Rope);

struct RopeByteChunks<'a> {
    cursor: ChunkCursor<'a>,
    node_start: usize,
    node_end: usize,
    at_first: bool,
}

impl<'a> tree_sitter::TextProvider<&'a [u8]> for RopeTextProvider<'a> {
    type I = RopeByteChunks<'a>;

    fn text(&mut self, node: tree_sitter::Node) -> Self::I {
        let range = node.byte_range();
        let start = range.start.min(self.0.len());
        let end = range.end.min(self.0.len());
        let cursor = self.0.chunk_cursor_at(start);
        RopeByteChunks {
            cursor,
            node_start: start,
            node_end: end,
            at_first: true,
        }
    }
}

impl<'a> Iterator for RopeByteChunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if !self.at_first && !self.cursor.next() {
            return None;
        }
        self.at_first = false;

        let chunk_byte_start = self.cursor.byte_offset();
        if chunk_byte_start >= self.node_end {
            return None;
        }

        let chunk = self.cursor.chunk().as_bytes();
        let start_in_chunk = self.node_start.saturating_sub(chunk_byte_start);
        let end_in_chunk = (self.node_end - chunk_byte_start).min(chunk.len());
        if start_in_chunk >= end_in_chunk {
            return None;
        }
        Some(&chunk[start_in_chunk..end_in_chunk])
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ViewportCacheKey {
    revision: u64,
    start: usize,
    end: usize,
    resolver_ptr: usize,
}

type ViewportCacheEntry = (ViewportCacheKey, Vec<(Range<usize>, HighlightStyle)>);

/// Incremental Tree-sitter syntax highlighter with automatic zero-AST large-YAML fast path
/// and per-viewport result caching.
pub struct TreeSitterSyntaxHighlighter {
    language: EditorLanguage,
    query: Query,
    parser: Parser,
    query_cursor: RefCell<QueryCursor>,
    text: Rope,
    tree: Option<Tree>,
    fast_yaml_mode: bool,
    revision: u64,
    viewport_cache: RefCell<Vec<ViewportCacheEntry>>,
}

impl TreeSitterSyntaxHighlighter {
    /// Creates a new syntax highlighter for `language`.
    pub fn new(language: EditorLanguage) -> Self {
        let grammar = language.grammar();
        let mut parser = Parser::new();
        parser
            .set_language(&grammar)
            .expect("bundled tree-sitter grammar must load");
        let query = Query::new(&grammar, language.highlights_query())
            .expect("bundled tree-sitter highlight query must compile");
        Self {
            language,
            query,
            parser,
            query_cursor: RefCell::new(QueryCursor::new()),
            text: Rope::new(),
            tree: None,
            fast_yaml_mode: false,
            revision: 0,
            viewport_cache: RefCell::new(Vec::with_capacity(VIEWPORT_STYLE_CACHE_CAPACITY)),
        }
    }

    /// Returns the language of this highlighter.
    pub const fn language(&self) -> EditorLanguage {
        self.language
    }

    /// Returns `true` when this highlighter is currently serving a large YAML buffer via
    /// the zero-AST viewport lexer.
    pub const fn is_fast_yaml_mode(&self) -> bool {
        self.fast_yaml_mode
    }

    /// Returns the last parsed syntax tree, if available.
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.viewport_cache.borrow_mut().clear();
    }

    /// Switches into zero-AST fast-YAML mode for `text`, releasing any prior AST on the
    /// background dropper thread.
    pub(crate) fn update_fast_yaml(&mut self, text: &Rope) {
        if let Some(old) = self.tree.take() {
            drop_in_background(old);
        }
        self.fast_yaml_mode = true;
        self.text = text.clone();
        self.bump_revision();
    }

    /// Applies an edit to the existing tree and updates the stored text without reparsing.
    pub fn edit_tree(&mut self, edit: Option<InputEdit>, text: &Rope) {
        self.fast_yaml_mode = false;
        if let (Some(edit), Some(tree)) = (edit, self.tree.as_mut()) {
            tree.edit(&edit);
        }
        self.text = text.clone();
        self.bump_revision();
    }

    /// Incrementally parses `text`, returning `false` if parsing exceeded `timeout`.
    pub fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        timeout: Option<Duration>,
    ) -> bool {
        self.update_edits(edit.as_slice(), text, timeout)
    }

    /// Applies a batch of edits and reparses once, returning `false` on timeout.
    pub fn update_edits(
        &mut self,
        edits: &[InputEdit],
        text: &Rope,
        timeout: Option<Duration>,
    ) -> bool {
        if self.language == EditorLanguage::Yaml && is_large_rope(text) {
            self.update_fast_yaml(text);
            return true;
        }

        if !self.fast_yaml_mode && self.text == *text && self.tree.is_some() {
            return true;
        }
        self.fast_yaml_mode = false;

        let mut old_tree = self.tree.take();
        if let Some(tree) = old_tree.as_mut() {
            if edits.is_empty() {
                old_tree = None;
            } else {
                for edit in edits {
                    tree.edit(edit);
                }
            }
        }

        let mut timed_out = false;
        let start = Instant::now();
        let mut progress = |_: &tree_sitter::ParseState| -> ControlFlow<()> {
            let Some(budget) = timeout else {
                return ControlFlow::Continue(());
            };
            if start.elapsed() > budget {
                timed_out = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        };

        let options = ParseOptions::new().progress_callback(&mut progress);
        let new_tree = self.parser.parse_with_options(
            &mut |offset, _| parse_input_bytes(text, offset),
            old_tree.as_ref(),
            Some(options),
        );

        if timed_out || new_tree.is_none() {
            self.parser.reset();
            self.tree = old_tree;
            self.text = text.clone();
            self.bump_revision();
            return false;
        }

        if let Some(old) = old_tree {
            drop_in_background(old);
        }
        self.tree = new_tree;
        self.text = text.clone();
        self.bump_revision();
        true
    }

    /// Installs a syntax tree parsed on a background thread if `text` still matches.
    pub(crate) fn apply_background_tree(&mut self, tree: Tree, text: &Rope) {
        if self.fast_yaml_mode || self.text != *text {
            drop_in_background(tree);
            return;
        }
        if let Some(old) = self.tree.replace(tree) {
            drop_in_background(old);
        }
        self.bump_revision();
    }

    /// Computes ordered, non-overlapping highlight style runs covering `range`.
    pub fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if range.is_empty() {
            return Vec::new();
        }

        let cache_key = ViewportCacheKey {
            revision: self.revision,
            start: range.start,
            end: range.end,
            resolver_ptr: (resolver as *const dyn HighlightStyleResolver).cast::<()>() as usize,
        };

        {
            let cache = self.viewport_cache.borrow();
            if let Some((_, cached)) = cache.iter().find(|(key, _)| *key == cache_key) {
                return cached.clone();
            }
        }

        let computed = if self.fast_yaml_mode {
            highlight_yaml_range(&self.text, range, resolver)
        } else {
            self.compute_tree_sitter_styles(range, resolver)
        };

        let mut cache = self.viewport_cache.borrow_mut();
        if cache.len() >= VIEWPORT_STYLE_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push((cache_key, computed.clone()));
        computed
    }

    fn compute_tree_sitter_styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let Some(tree) = self.tree.as_ref() else {
            return vec![(range.clone(), HighlightStyle::default())];
        };

        let mut cursor = self.query_cursor.borrow_mut();
        cursor.set_byte_range(range.clone());
        let mut matches =
            cursor.matches(&self.query, tree.root_node(), RopeTextProvider(&self.text));

        let mut captures: Vec<(Range<usize>, usize, HighlightStyle)> = Vec::new();
        while let Some(query_match) = matches.next() {
            let pattern_index = query_match.pattern_index;
            for cap in query_match.captures {
                let Some(name) = self.query.capture_names().get(cap.index as usize) else {
                    continue;
                };
                let Some(style) = resolver.style(name) else {
                    continue;
                };

                let raw = cap.node.start_byte()..cap.node.end_byte();
                let clipped_start = raw.start.max(range.start).min(self.text.len());
                let clipped_end = raw.end.min(range.end).min(self.text.len());
                if clipped_start >= clipped_end {
                    continue;
                }
                let snapped_start = self.text.clip_offset(clipped_start, Bias::Left);
                let snapped_end = self.text.clip_offset(clipped_end, Bias::Right);
                if snapped_start >= snapped_end {
                    continue;
                }
                captures.push((snapped_start..snapped_end, pattern_index, style));
            }
        }
        drop(cursor);

        if captures.is_empty() {
            return vec![(range.clone(), HighlightStyle::default())];
        }

        // Order so broader outer ranges come first and narrower inner ranges or
        // later (more specific) query patterns override them during merge.
        captures.sort_by(|a, b| {
            let len_a = a.0.len();
            let len_b = b.0.len();
            len_b
                .cmp(&len_a)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.0.start.cmp(&b.0.start))
        });

        let style_inputs: Vec<(Range<usize>, HighlightStyle)> = captures
            .into_iter()
            .map(|(span, _, style)| (span, style))
            .collect();

        unique_styles(range, style_inputs)
    }

    /// Extracts structural fold ranges from the current document.
    pub fn fold_ranges(&self, text: &Rope) -> Vec<FoldRange> {
        if self.fast_yaml_mode {
            return extract_top_level_yaml_folds(text);
        }
        self.tree
            .as_ref()
            .map(|tree| extract_fold_ranges(self.language, tree, text))
            .unwrap_or_default()
    }
}

impl Drop for TreeSitterSyntaxHighlighter {
    fn drop(&mut self) {
        if let Some(tree) = self.tree.take() {
            drop_in_background(tree);
        }
    }
}

fn drop_in_background(value: impl Send + 'static) {
    static DROPPER: OnceLock<Option<mpsc::Sender<Box<dyn Send>>>> = OnceLock::new();
    let dropper = DROPPER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Box<dyn Send>>();
        std::thread::Builder::new()
            .name("verve-syntax-tree-drop".into())
            .spawn(move || receiver.into_iter().for_each(drop))
            .ok()?;
        Some(sender)
    });
    if let Some(dropper) = dropper {
        let _ = dropper.send(Box::new(value));
    }
}

/// `gpui-base` [`InputHighlighter`] implementation wrapping [`TreeSitterSyntaxHighlighter`].
pub(crate) struct TreeSitterInputHighlighter {
    inner: Rc<RefCell<TreeSitterSyntaxHighlighter>>,
    parse_task: Rc<RefCell<Option<Task<()>>>>,
}

impl TreeSitterInputHighlighter {
    pub(crate) fn new(language: EditorLanguage) -> Self {
        Self {
            inner: Rc::new(RefCell::new(TreeSitterSyntaxHighlighter::new(language))),
            parse_task: Rc::new(RefCell::new(None)),
        }
    }

    fn finish_update(
        &mut self,
        completed: bool,
        text: &Rope,
        folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if completed {
            self.parse_task.borrow_mut().take();
            return;
        }

        let highlighter = self.inner.clone();
        let parse_task = self.parse_task.clone();
        let language = highlighter.borrow().language();
        let old_tree = highlighter.borrow().tree().cloned();
        let text = text.clone();
        let text_for_apply = text.clone();
        let cancel = Arc::new(AtomicBool::new(false));

        let task = cx.spawn_in(window, async move |entity, cx| {
            struct CancelOnDrop(Arc<AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _cancel_guard = CancelOnDrop(cancel.clone());
            cx.background_executor().timer(PARSE_DEBOUNCE).await;

            let parse_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut parser = Parser::new();
                    parser.set_language(&language.grammar()).ok()?;
                    let mut progress = |_: &tree_sitter::ParseState| {
                        if parse_cancel.load(Ordering::Relaxed) {
                            ControlFlow::Break(())
                        } else {
                            ControlFlow::Continue(())
                        }
                    };
                    let options = ParseOptions::new().progress_callback(&mut progress);
                    let tree = parser.parse_with_options(
                        &mut |offset, _| parse_input_bytes(&text, offset),
                        old_tree.as_ref(),
                        Some(options),
                    )?;
                    if parse_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let folds = if folding {
                        extract_fold_ranges(language, &tree, &text)
                    } else {
                        Vec::new()
                    };
                    Some((tree, folds))
                })
                .await;

            if let Some((tree, folds)) = result {
                highlighter
                    .borrow_mut()
                    .apply_background_tree(tree, &text_for_apply);
                let _ = entity.update(cx, |state, cx| {
                    state.apply_highlighter_fold_candidates(folds, cx);
                });
            }
        });
        parse_task.borrow_mut().replace(task);
    }
}

impl InputHighlighter for TreeSitterInputHighlighter {
    fn language(&self) -> SharedString {
        self.inner.borrow().language().into()
    }

    fn update(
        &mut self,
        edit: Option<BaseInputEdit>,
        text: &Rope,
        folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let edit = edit.map(to_tree_sitter_edit);
        let completed = {
            let mut highlighter = self.inner.borrow_mut();
            if highlighter.language() == EditorLanguage::Yaml && is_large_rope(text) {
                highlighter.update_fast_yaml(text);
                true
            } else if text.len() > SYNC_PARSE_MAX_BYTES {
                highlighter.edit_tree(edit, text);
                false
            } else {
                highlighter.update(edit, text, Some(SYNC_PARSE_TIMEOUT))
            }
        };
        self.finish_update(completed, text, folding, window, cx);
    }

    fn update_batch(
        &mut self,
        edits: &[(BaseInputEdit, Rope)],
        folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let Some((_, text)) = edits.last() else {
            return;
        };
        let edits: Vec<InputEdit> = edits
            .iter()
            .map(|(edit, _)| to_tree_sitter_edit(*edit))
            .collect();
        let completed = {
            let mut highlighter = self.inner.borrow_mut();
            if highlighter.language() == EditorLanguage::Yaml && is_large_rope(text) {
                highlighter.update_fast_yaml(text);
                true
            } else if text.len() > SYNC_PARSE_MAX_BYTES {
                for edit in edits {
                    highlighter.edit_tree(Some(edit), text);
                }
                false
            } else {
                highlighter.update_edits(&edits, text, Some(SYNC_PARSE_TIMEOUT))
            }
        };
        self.finish_update(completed, text, folding, window, cx);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        self.inner.borrow().styles(range, resolver)
    }

    fn fold_ranges(&self, text: &Rope) -> Vec<FoldRange> {
        self.inner.borrow().fold_ranges(text)
    }

    fn fold_ranges_for_edit(&self, range: Range<usize>, text: &Rope) -> Vec<FoldRange> {
        let inner = self.inner.borrow();
        if inner.is_fast_yaml_mode() {
            // Preserve existing top-level section folds without rescanning 10k+ lines per edit.
            return Vec::new();
        }
        let start_row = text.offset_to_point(range.start.min(text.len())).row;
        let end_row = text.offset_to_point(range.end.min(text.len())).row;
        inner
            .tree()
            .map(|tree| {
                extract_fold_ranges_in_rows(inner.language(), tree, text, start_row..=end_row)
            })
            .unwrap_or_default()
    }
}

fn to_tree_sitter_edit(edit: BaseInputEdit) -> InputEdit {
    InputEdit {
        start_byte: edit.start_byte,
        old_end_byte: edit.old_end_byte,
        new_end_byte: edit.new_end_byte,
        start_position: Point::new(edit.start_position.row, edit.start_position.column),
        old_end_position: Point::new(edit.old_end_position.row, edit.old_end_position.column),
        new_end_position: Point::new(edit.new_end_position.row, edit.new_end_position.column),
    }
}

fn is_foldable_node(language: EditorLanguage, kind: &str) -> bool {
    match language {
        EditorLanguage::Yaml => matches!(
            kind,
            "block_mapping_pair" | "block_sequence" | "flow_mapping" | "flow_sequence"
        ),
        EditorLanguage::JavaScript => matches!(
            kind,
            "statement_block"
                | "object"
                | "array"
                | "function_declaration"
                | "arrow_function"
                | "class_body"
        ),
    }
}

fn extract_fold_ranges(language: EditorLanguage, tree: &Tree, text: &Rope) -> Vec<FoldRange> {
    extract_fold_ranges_in_rows(language, tree, text, 0..=usize::MAX)
}

fn extract_fold_ranges_in_rows(
    language: EditorLanguage,
    tree: &Tree,
    text: &Rope,
    rows: RangeInclusive<usize>,
) -> Vec<FoldRange> {
    fn collect(
        language: EditorLanguage,
        node: tree_sitter::Node,
        text: &Rope,
        rows: &RangeInclusive<usize>,
        ranges: &mut Vec<FoldRange>,
    ) {
        let start = node.start_position().row;
        let end = node.end_position().row;
        if end == start || end + 1 < *rows.start() || start > *rows.end() {
            return;
        }
        if is_foldable_node(language, node.kind())
            && let Some(range) = fold_range_for_node(node, text)
        {
            ranges.push(range);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            collect(language, child, text, rows, ranges);
        }
    }

    let root = tree.root_node();
    let mut ranges = Vec::new();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        collect(language, child, text, &rows, &mut ranges);
    }
    ranges.sort_by_key(|range| range.start_line);
    ranges.dedup_by_key(|range| range.start_line);
    ranges
}

fn fold_range_for_node(node: tree_sitter::Node, text: &Rope) -> Option<FoldRange> {
    let start = node.start_position().row;
    let end = node.end_position().row;
    let start_line = text.get_line(start, LineType::LF)?.to_string();
    let end_line = text.get_line(end, LineType::LF)?.to_string();
    let line_start = text.line_to_byte_idx(end, LineType::LF);
    let rest = end_line.get(node.end_byte().checked_sub(line_start)?..)?;
    if closes_opened_bracket(&start_line, &end_line) || has_code_after(rest) {
        (end - start >= 2).then(|| FoldRange::new(start, end))
    } else {
        Some(FoldRange::new(start, end + 1))
    }
}

fn closes_opened_bracket(first_row: &str, last_row: &str) -> bool {
    let Some(open) = first_row.trim_end().chars().last() else {
        return false;
    };
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        _ => return false,
    };
    last_row.trim_start().starts_with(close)
}

fn has_code_after(rest: &str) -> bool {
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ';' || c == ',');
    !(rest.is_empty() || rest.starts_with("//") || rest.starts_with('#'))
}

/// Flattens overlapping highlight spans into ordered, non-overlapping runs covering `total_range`.
pub(crate) fn unique_styles(
    total_range: &Range<usize>,
    styles: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let styles: Vec<_> = styles
        .into_iter()
        .filter(|(range, _)| !range.is_empty())
        .collect();

    if styles.is_empty() {
        return vec![(total_range.clone(), HighlightStyle::default())];
    }

    let mut intervals: Vec<(usize, bool, usize)> = Vec::with_capacity(styles.len() * 2 + 2);
    for (i, (range, _)) in styles.iter().enumerate() {
        intervals.push((range.start, true, i));
        intervals.push((range.end, false, i));
    }
    intervals.push((total_range.start, true, usize::MAX));
    intervals.push((total_range.end, false, usize::MAX));

    intervals.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut significant_boundaries: BTreeSet<usize> = BTreeSet::new();
    for (range, _) in &styles {
        significant_boundaries.insert(range.end);
    }

    let mut result: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(styles.len() + 2);
    // Keep `active` sorted in ascending index order in-place so each interval merges without cloning/sorting.
    let mut active: Vec<usize> = Vec::with_capacity(8);
    let mut last_pos = total_range.start;

    for (pos, is_start, idx) in intervals {
        let is_boundary = idx == usize::MAX;
        if pos > last_pos {
            let combined = if active.is_empty() {
                HighlightStyle::default()
            } else {
                let mut combined = HighlightStyle::default();
                for &active_idx in &active {
                    merge_highlight_style(&mut combined, &styles[active_idx].1);
                }
                combined
            };
            result.push((last_pos..pos, combined));
        }

        if !is_boundary {
            if is_start {
                if let Err(insert_pos) = active.binary_search(&idx) {
                    active.insert(insert_pos, idx);
                }
            } else if let Ok(remove_pos) = active.binary_search(&idx) {
                active.remove(remove_pos);
            }
        }
        last_pos = pos;
    }

    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(result.len());
    for (range, style) in result {
        if let Some((last_range, last_style)) = merged.last_mut()
            && last_range.end == range.start
            && *last_style == style
            && !significant_boundaries.contains(&range.start)
        {
            last_range.end = range.end;
            continue;
        }
        merged.push((range, style));
    }

    merged
}

fn merge_highlight_style(style: &mut HighlightStyle, other: &HighlightStyle) {
    if let Some(color) = other.color {
        style.color = Some(color);
    }
    if let Some(font_weight) = other.font_weight {
        style.font_weight = Some(font_weight);
    }
    if let Some(font_style) = other.font_style {
        style.font_style = Some(font_style);
    }
    if let Some(background_color) = other.background_color {
        style.background_color = Some(background_color);
    }
    if let Some(underline) = other.underline {
        style.underline = Some(underline);
    }
    if let Some(strikethrough) = other.strikethrough {
        style.strikethrough = Some(strikethrough);
    }
    if let Some(fade_out) = other.fade_out {
        style.fade_out = Some(fade_out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::MaterialHighlightTheme;
    use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme};

    fn assert_sorted_non_overlapping(
        range: Range<usize>,
        styles: &[(Range<usize>, HighlightStyle)],
    ) {
        assert!(!styles.is_empty(), "expected non-empty style runs");
        let mut cursor = range.start;
        for (span, _) in styles {
            assert!(
                span.start < span.end,
                "style span must be non-empty: {span:?}"
            );
            assert_eq!(
                span.start, cursor,
                "style spans must be contiguous and non-overlapping"
            );
            assert!(span.end <= range.end, "style span exceeded range");
            cursor = span.end;
        }
        assert_eq!(cursor, range.end, "style spans must cover the full range");
    }

    #[test]
    fn highlights_and_folds_realistic_mihomo_yaml() {
        let yaml = r#"# Verve profile
mixed-port: 7890
allow-lan: false
mode: rule
dns:
  enable: true
  enhanced-mode: fake-ip
  nameserver:
    - https://1.1.1.1/dns-query
    - 223.5.5.5
rules:
  - DOMAIN-SUFFIX,github.com,Proxy
  - MATCH,DIRECT
"#;
        let rope = Rope::from_str(yaml);
        let mut highlighter = TreeSitterSyntaxHighlighter::new(EditorLanguage::Yaml);
        assert!(highlighter.update(None, &rope, None));
        assert!(!highlighter.is_fast_yaml_mode());

        let theme = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Dark,
            Some(DEFAULT_SEED_ARGB),
            true,
        ));
        let full = 0..rope.len();
        let styles = highlighter.styles(&full, &theme);
        assert_sorted_non_overlapping(full.clone(), &styles);

        // Second identical viewport query hits cache and returns identical spans.
        let cached = highlighter.styles(&full, &theme);
        assert_eq!(cached, styles);

        // Verify colored spans exist for properties, numbers, booleans, strings, comments.
        let colored_count = styles.iter().filter(|(_, s)| s.color.is_some()).count();
        assert!(colored_count >= 10, "expected rich YAML highlight spans");

        // Verify key `mixed-port` resolved as @property (primary), not @string!
        let key_start = yaml.find("mixed-port").unwrap();
        let key_style = styles
            .iter()
            .find(|(span, _)| span.start <= key_start && key_start < span.end)
            .map(|(_, style)| *style)
            .unwrap();
        assert_eq!(key_style, theme.style("property").unwrap());

        // Verify structural fold ranges exist for `dns:`, `nameserver:`, `rules:`.
        let folds = highlighter.fold_ranges(&rope);
        assert!(
            folds.iter().any(|f| f.start_line == 4),
            "expected fold for dns: block, got {folds:?}"
        );
        assert!(
            folds.iter().any(|f| f.start_line == 10),
            "expected fold for rules: block, got {folds:?}"
        );
    }

    #[test]
    fn switches_to_fast_yaml_mode_for_large_subscription_yamls() {
        let mut yaml = String::with_capacity(2_500 * 42);
        yaml.push_str("mixed-port: 7890\nrules:\n");
        for i in 0..2_000 {
            yaml.push_str(&format!(
                "  - DOMAIN-SUFFIX,site-{i:04}.example.com,PROXY\n"
            ));
        }
        assert!(is_large_document(&yaml));
        let rope = Rope::from_str(&yaml);
        assert!(is_large_rope(&rope));

        let mut highlighter = TreeSitterSyntaxHighlighter::new(EditorLanguage::Yaml);
        assert!(highlighter.update(None, &rope, Some(SYNC_PARSE_TIMEOUT)));
        assert!(highlighter.is_fast_yaml_mode());
        assert!(
            highlighter.tree().is_none(),
            "fast YAML mode should hold no AST"
        );

        let theme = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Light,
            Some(DEFAULT_SEED_ARGB),
            false,
        ));
        let start = rope.line_start_offset(1_000);
        let end = rope.line_start_offset(1_040);
        let styles = highlighter.styles(&(start..end), &theme);
        assert_sorted_non_overlapping(start..end, &styles);

        let folds = highlighter.fold_ranges(&rope);
        assert!(
            folds.iter().any(|f| f.start_line == 1),
            "expected top-level fold for rules: block, got {folds:?}"
        );
    }

    #[test]
    fn highlights_and_folds_javascript_override_script() {
        let js = r#"// Verve JavaScript override
function main(config, profileName) {
  const extra = [
    "DOMAIN-SUFFIX,example.com,DIRECT",
  ];
  if (Array.isArray(config.rules)) {
    config.rules.unshift(...extra);
  }
  console.log(`applied to ${profileName}`);
  return config;
}
"#;
        let rope = Rope::from_str(js);
        let mut highlighter = TreeSitterSyntaxHighlighter::new(EditorLanguage::JavaScript);
        assert!(highlighter.update(None, &rope, None));

        let theme = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Light,
            Some(DEFAULT_SEED_ARGB),
            false,
        ));
        let full = 0..rope.len();
        let styles = highlighter.styles(&full, &theme);
        assert_sorted_non_overlapping(full, &styles);

        // Verify `function` is highlighted as keyword and `main` as function.
        let fn_kw_start = js.find("function").unwrap();
        let fn_kw_style = styles
            .iter()
            .find(|(span, _)| span.start <= fn_kw_start && fn_kw_start < span.end)
            .unwrap()
            .1;
        assert_eq!(fn_kw_style, theme.style("keyword").unwrap());

        let main_start = js.find("main").unwrap();
        let main_style = styles
            .iter()
            .find(|(span, _)| span.start <= main_start && main_start < span.end)
            .unwrap()
            .1;
        assert_eq!(main_style, theme.style("function").unwrap());

        // Verify fold ranges exist for function/block/array.
        let folds = highlighter.fold_ranges(&rope);
        assert!(
            folds.iter().any(|f| f.start_line == 1),
            "expected fold for function main, got {folds:?}"
        );
        assert!(
            folds.iter().any(|f| f.start_line == 2),
            "expected fold for extra array, got {folds:?}"
        );
    }
}
