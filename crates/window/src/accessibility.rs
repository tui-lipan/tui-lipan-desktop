//! Incremental AccessKit bridge translating `tui-lipan`'s [`SemanticTree`] into platform
//! accessibility trees and routing assistive-technology [`ActionRequest`]s back as
//! [`HostSemanticAction`]s.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use accesskit::{
    Action, ActionData, ActionRequest, Invalid, Live, Node, NodeId, Rect, Role, TextDirection,
    TextPosition, TextSelection, Toggled, TreeId, TreeInfo, TreeUpdate,
};
use accesskit_winit::Adapter;
use tui_lipan::automation::{
    SemanticAction, SemanticChecked, SemanticLive, SemanticNode, SemanticNodeId, SemanticRole,
    SemanticText, SemanticTextPosition, SemanticTree,
};
use tui_lipan::host::{HostSemanticAction, HostSemanticActionKind, SemanticScrollDirection};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::Window;

use crate::host::{LoopEvent, Viewport};

const WINDOW_ROOT_ID: NodeId = NodeId(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NodeKey {
    WindowRoot,
    Semantic(SemanticNodeId),
    TextRun(SemanticNodeId, usize),
    /// The gutter text in front of the line's `TextRun`.
    TextMarker(SemanticNodeId, usize),
}

/// Whether the platform's screen reader itself speaks a description that changes on or around the
/// focus. Orca does.
const READER_SPEAKS_DESCRIPTIONS: bool = cfg!(all(unix, not(target_os = "macos")));

/// Pure, headless-testable incremental builder and differ from [`SemanticTree`] to AccessKit
/// [`TreeUpdate`]s, plus reverse translation of AccessKit [`ActionRequest`]s.
///
/// The tree is always constructed from `tui-lipan`'s [`SemanticTree`], never from rendered cells.
#[derive(Debug)]
pub struct AccessibilityTree {
    next_id: u64,
    key_to_id: HashMap<NodeKey, NodeId>,
    id_to_key: HashMap<NodeId, NodeKey>,
    /// Flat character start offset of each line in a node's `SemanticText`, used to map
    /// `Action::SetTextSelection` targeting a `TextRun` back to flat character indices.
    text_line_starts: HashMap<SemanticNodeId, Vec<usize>>,
    committed: HashMap<NodeId, Node>,
    committed_focus: Option<NodeId>,
    initialized: bool,
    last_changed_nodes: usize,
}

impl Default for AccessibilityTree {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessibilityTree {
    /// Creates an empty, uninitialized accessibility tree builder.
    pub fn new() -> Self {
        let mut key_to_id = HashMap::new();
        let mut id_to_key = HashMap::new();
        key_to_id.insert(NodeKey::WindowRoot, WINDOW_ROOT_ID);
        id_to_key.insert(WINDOW_ROOT_ID, NodeKey::WindowRoot);
        Self {
            next_id: 1,
            key_to_id,
            id_to_key,
            text_line_starts: HashMap::new(),
            committed: HashMap::new(),
            committed_focus: None,
            initialized: false,
            last_changed_nodes: 0,
        }
    }

    /// Resets committed state (for example when assistive technology deactivates).
    pub fn reset(&mut self) {
        self.committed.clear();
        self.committed_focus = None;
        self.text_line_starts.clear();
        self.initialized = false;
        self.last_changed_nodes = 0;
    }

    /// Number of nodes emitted in the most recent update (`0` when unchanged).
    pub fn last_changed_node_count(&self) -> usize {
        self.last_changed_nodes
    }

    /// Updates the retained AccessKit tree from `semantic` and returns whether anything changed.
    pub fn sync(
        &mut self,
        semantic: &SemanticTree,
        title: &str,
        cell_pixels: [u32; 2],
        window_size: [u32; 2],
    ) -> bool {
        self.build_update(semantic, title, cell_pixels, window_size, [0, 0])
            .is_some()
    }

    /// Formats the currently committed AccessKit tree as an indented, deterministic summary for
    /// tests and diagnostics.
    pub fn format_snapshot(&self) -> String {
        let mut out = String::new();
        if self.committed.contains_key(&WINDOW_ROOT_ID) {
            self.write_snapshot_node(&mut out, WINDOW_ROOT_ID, 0);
        }
        out
    }

    fn write_snapshot_node(&self, out: &mut String, id: NodeId, depth: usize) {
        let Some(node) = self.committed.get(&id) else {
            return;
        };
        for _ in 0..depth {
            out.push_str("  ");
        }
        let _ = write!(out, "{:?}", node.role());
        if let Some(label) = node.label() {
            let _ = write!(out, " label={label:?}");
        }
        if let Some(value) = node.value() {
            let _ = write!(out, " value={value:?}");
        }
        if let Some(desc) = node.description() {
            let _ = write!(out, " desc={desc:?}");
        }
        if let Some(num) = node.numeric_value() {
            let _ = write!(out, " num={num}");
        }
        if self.committed_focus == Some(id) {
            out.push_str(" [focused]");
        }
        if node.is_disabled() {
            out.push_str(" [disabled]");
        }
        if node.is_read_only() {
            out.push_str(" [readonly]");
        }
        if node.invalid().is_some() {
            out.push_str(" [invalid]");
        }
        if node.is_busy() {
            out.push_str(" [busy]");
        }
        if node.is_modal() {
            out.push_str(" [modal]");
        }
        if let Some(toggled) = node.toggled() {
            let _ = write!(out, " toggled={toggled:?}");
        }
        if let Some(selected) = node.is_selected() {
            let _ = write!(out, " selected={selected}");
        }
        if let Some(expanded) = node.is_expanded() {
            let _ = write!(out, " expanded={expanded}");
        }
        if let Some(level) = node.level() {
            let _ = write!(out, " level={level}");
        }
        if let Some(live) = node.live() {
            let _ = write!(out, " live={live:?}");
        }
        if let Some(sel) = node.text_selection() {
            let anchor_line = self
                .id_to_key
                .get(&sel.anchor.node)
                .and_then(|k| match k {
                    NodeKey::TextRun(_, line) => Some(*line),
                    _ => None,
                })
                .unwrap_or(0);
            let focus_line = self
                .id_to_key
                .get(&sel.focus.node)
                .and_then(|k| match k {
                    NodeKey::TextRun(_, line) => Some(*line),
                    _ => None,
                })
                .unwrap_or(0);
            let _ = write!(
                out,
                " sel=({anchor_line}:{}..{focus_line}:{})",
                sel.anchor.character_index, sel.focus.character_index
            );
        }
        out.push('\n');
        for &child in node.children() {
            self.write_snapshot_node(out, child, depth + 1);
        }
    }

    pub(crate) fn build_update(
        &mut self,
        semantic: &SemanticTree,
        title: &str,
        cell_pixels: [u32; 2],
        window_size: [u32; 2],
        origin: [u32; 2],
    ) -> Option<TreeUpdate> {
        let mut built: HashMap<NodeId, Node> = HashMap::new();
        let mut live_keys: HashSet<NodeKey> = HashSet::new();
        let mut next_line_starts: HashMap<SemanticNodeId, Vec<usize>> = HashMap::new();
        let mut focus_id: Option<NodeId> = None;

        live_keys.insert(NodeKey::WindowRoot);
        let mut root_children = Vec::with_capacity(semantic.root.children.len());
        for child in &semantic.root.children {
            let child_id = self.build_semantic_node(
                child,
                None,
                cell_pixels,
                &mut built,
                &mut live_keys,
                &mut next_line_starts,
                &mut focus_id,
            );
            if origin != [0, 0]
                && let Some(node) = built.get_mut(&child_id)
            {
                node.set_transform(accesskit::Affine::translate((
                    f64::from(origin[0]),
                    f64::from(origin[1]),
                )));
            }
            root_children.push(child_id);
        }

        if READER_SPEAKS_DESCRIPTIONS {
            silence_spoken_descriptions(&semantic.root, &mut built);
        }

        let mut window_node = Node::new(Role::Window);
        if !title.is_empty() {
            window_node.set_label(title);
        }
        window_node.set_bounds(Rect::new(
            0.0,
            0.0,
            f64::from(window_size[0]),
            f64::from(window_size[1]),
        ));
        window_node.set_children(root_children);
        built.insert(WINDOW_ROOT_ID, window_node);

        let focus = focus_id.unwrap_or(WINDOW_ROOT_ID);

        // Prune IDs for nodes no longer in the semantic tree.
        self.key_to_id.retain(|key, id| {
            if live_keys.contains(key) {
                true
            } else {
                self.id_to_key.remove(id);
                false
            }
        });
        self.text_line_starts = next_line_starts;

        if !self.initialized {
            self.initialized = true;
            self.committed_focus = Some(focus);
            self.last_changed_nodes = built.len();
            let nodes = ordered_nodes(&built, WINDOW_ROOT_ID);
            self.committed = built;
            return Some(TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(WINDOW_ROOT_ID)),
                tree_id: TreeId::ROOT,
                focus,
            });
        }

        let mut changed_ids = Vec::new();
        for (&id, node) in &built {
            if self.committed.get(&id) != Some(node) {
                changed_ids.push(id);
            }
        }
        changed_ids.sort_unstable();

        if changed_ids.is_empty() && self.committed_focus == Some(focus) {
            self.last_changed_nodes = 0;
            return None;
        }

        let nodes: Vec<(NodeId, Node)> = changed_ids
            .iter()
            .filter_map(|id| built.get(id).map(|node| (*id, node.clone())))
            .collect();
        self.last_changed_nodes = nodes.len();
        self.committed = built;
        self.committed_focus = Some(focus);

        Some(TreeUpdate {
            nodes,
            tree: None,
            tree_id: TreeId::ROOT,
            focus,
        })
    }

    pub(crate) fn translate_action(&self, request: &ActionRequest) -> Option<HostSemanticAction> {
        let target = match self.id_to_key.get(&request.target_node)? {
            NodeKey::Semantic(id) | NodeKey::TextRun(id, _) | NodeKey::TextMarker(id, _) => *id,
            NodeKey::WindowRoot => return None,
        };

        let kind = match request.action {
            Action::Click => HostSemanticActionKind::Activate,
            Action::Focus => HostSemanticActionKind::Focus,
            Action::Expand => HostSemanticActionKind::Expand,
            Action::Collapse => HostSemanticActionKind::Collapse,
            Action::Increment => HostSemanticActionKind::Increment,
            Action::Decrement => HostSemanticActionKind::Decrement,
            Action::ScrollUp => HostSemanticActionKind::Scroll(SemanticScrollDirection::Up),
            Action::ScrollDown => HostSemanticActionKind::Scroll(SemanticScrollDirection::Down),
            Action::ScrollLeft => HostSemanticActionKind::Scroll(SemanticScrollDirection::Left),
            Action::ScrollRight => HostSemanticActionKind::Scroll(SemanticScrollDirection::Right),
            Action::SetValue => match request.data.as_ref()? {
                ActionData::Value(text) => HostSemanticActionKind::SetTextValue(text.to_string()),
                ActionData::NumericValue(value) => HostSemanticActionKind::SetNumericValue(*value),
                _ => return None,
            },
            Action::ReplaceSelectedText => match request.data.as_ref()? {
                ActionData::Value(text) => {
                    HostSemanticActionKind::ReplaceSelectedText(text.to_string())
                }
                _ => return None,
            },
            Action::SetTextSelection => match request.data.as_ref()? {
                ActionData::SetTextSelection(sel) => {
                    let (anchor_owner, anchor) = self.resolve_text_position(sel.anchor)?;
                    let (focus_owner, focus) = self.resolve_text_position(sel.focus)?;
                    if anchor_owner != focus_owner {
                        return None;
                    }
                    return Some(HostSemanticAction::new(
                        anchor_owner,
                        HostSemanticActionKind::SetTextSelection { anchor, focus },
                    ));
                }
                _ => return None,
            },
            _ => return None,
        };

        Some(HostSemanticAction::new(target, kind))
    }

    fn resolve_text_position(&self, pos: TextPosition) -> Option<(SemanticNodeId, usize)> {
        let (owner, line_idx, character) = match *self.id_to_key.get(&pos.node)? {
            NodeKey::TextRun(owner, line_idx) => (owner, line_idx, pos.character_index),
            // The widget has no positions inside a marker, only the start of its line.
            NodeKey::TextMarker(owner, line_idx) => (owner, line_idx, 0),
            NodeKey::WindowRoot | NodeKey::Semantic(_) => return None,
        };
        let starts = self.text_line_starts.get(&owner)?;
        let line_start = *starts.get(line_idx)?;
        Some((owner, line_start.saturating_add(character)))
    }

    fn id_for(&mut self, key: NodeKey) -> NodeId {
        if let Some(&id) = self.key_to_id.get(&key) {
            return id;
        }
        let id = NodeId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.key_to_id.insert(key, id);
        self.id_to_key.insert(id, key);
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn build_semantic_node(
        &mut self,
        semantic: &SemanticNode,
        parent_role: Option<SemanticRole>,
        cell_pixels: [u32; 2],
        built: &mut HashMap<NodeId, Node>,
        live_keys: &mut HashSet<NodeKey>,
        line_starts: &mut HashMap<SemanticNodeId, Vec<usize>>,
        focus_id: &mut Option<NodeId>,
    ) -> NodeId {
        let key = NodeKey::Semantic(semantic.id);
        live_keys.insert(key);
        let id = self.id_for(key);
        if semantic.focused {
            *focus_id = Some(id);
        }

        let role = map_role(semantic, parent_role);
        let mut node = Node::new(role);
        if semantic.bounds.w > 0 && semantic.bounds.h > 0 {
            node.set_bounds(cell_rect_to_pixels(semantic.bounds, cell_pixels));
        } else if semantic.live == SemanticLive::Off {
            node.set_hidden();
        }
        // A live region without cells, such as `Context::announce`, stays exposed and unbounded:
        // empty bounds would drop it from a clipping parent.

        apply_identity_and_states(&mut node, semantic, role);
        apply_actions(&mut node, semantic);

        let mut children = Vec::with_capacity(semantic.children.len());

        if let Some(text) = &semantic.text {
            let (run_ids, selection, starts) =
                self.build_text_runs(semantic, text, cell_pixels, built, live_keys);
            children.extend(run_ids);
            if let Some(selection) = selection {
                node.set_text_selection(selection);
            }
            line_starts.insert(semantic.id, starts);
        }

        let semantic_children_start = children.len();
        for child in &semantic.children {
            let child_id = self.build_semantic_node(
                child,
                Some(semantic.role),
                cell_pixels,
                built,
                live_keys,
                line_starts,
                focus_id,
            );
            children.push(child_id);
        }
        apply_container_metadata(
            &mut node,
            semantic,
            &children[semantic_children_start..],
            built,
        );

        if !children.is_empty() {
            node.set_children(children);
        }
        built.insert(id, node);
        id
    }

    /// Builds one `TextRun` per line, after a run of its own for the line's marker.
    ///
    /// Platform adapters read out only the text of runs and drop every other property a run has, so
    /// a marker has to be text to be read with its line. Carets and selections name a run and a
    /// character in it, which a separate marker run leaves alone.
    fn build_text_runs(
        &mut self,
        semantic: &SemanticNode,
        text: &SemanticText,
        cell_pixels: [u32; 2],
        built: &mut HashMap<NodeId, Node>,
        live_keys: &mut HashSet<NodeKey>,
    ) -> (Vec<NodeId>, Option<TextSelection>, Vec<usize>) {
        let mut child_ids = Vec::with_capacity(text.lines.len());
        let mut run_ids = Vec::with_capacity(text.lines.len());
        let mut line_starts = Vec::with_capacity(text.lines.len());
        let mut flat_offset = 0usize;
        let line_count = text.lines.len();
        let shown = text
            .lines
            .iter()
            .enumerate()
            .find_map(|(idx, line)| line.bounds.map(|bounds| (idx, bounds)));

        for (line_idx, line) in text.lines.iter().enumerate() {
            line_starts.push(flat_offset);
            let has_hard_break = line_idx + 1 < line_count && !line.soft_wrapped;
            let mut run_value = line.text.clone();
            if has_hard_break {
                run_value.push('\n');
            }

            let run_key = NodeKey::TextRun(semantic.id, line_idx);
            live_keys.insert(run_key);
            let run_id = self.id_for(run_key);
            let bounds = line
                .bounds
                .or_else(|| shown.map(|(idx, bounds)| scrolled_line_rect(bounds, idx, line_idx)));
            let run_rect = bounds.unwrap_or(semantic.bounds);
            let mut run_node = text_run(run_value, run_rect, cell_pixels);

            if let Some(marker) = &line.marker {
                let marker_key = NodeKey::TextMarker(semantic.id, line_idx);
                live_keys.insert(marker_key);
                let marker_id = self.id_for(marker_key);
                let value = format!("{marker} ");
                let rect = bounds.map_or(semantic.bounds, |bounds| {
                    gutter_rect(bounds, semantic.bounds, value.width())
                });
                let mut marker_node = text_run(value, rect, cell_pixels);
                marker_node.set_next_on_line(run_id);
                run_node.set_previous_on_line(marker_id);
                built.insert(marker_id, marker_node);
                child_ids.push(marker_id);
            }

            built.insert(run_id, run_node);
            child_ids.push(run_id);
            run_ids.push(run_id);

            let line_chars = line.text.chars().count();
            flat_offset = flat_offset.saturating_add(line_chars);
            if has_hard_break {
                flat_offset = flat_offset.saturating_add(1);
            }
        }

        let selection = text.caret.and_then(|caret| {
            let anchor = text.selection_anchor.unwrap_or(caret);
            let anchor_pos = to_accesskit_position(anchor, text, &run_ids)?;
            let focus_pos = to_accesskit_position(caret, text, &run_ids)?;
            Some(TextSelection {
                anchor: anchor_pos,
                focus: focus_pos,
            })
        });

        (child_ids, selection, line_starts)
    }
}

/// Turns off the live texts that repeat a description on the way to the focus, such as the error of
/// the focused input. The reader would say them twice.
fn silence_spoken_descriptions(root: &SemanticNode, built: &mut HashMap<NodeId, Node>) {
    let mut spoken = Vec::new();
    if !descriptions_to_focus(root, &mut spoken) || spoken.is_empty() {
        return;
    }
    for node in built.values_mut().filter(|node| node.live().is_some()) {
        let repeated = node.label().or(node.value()).is_some_and(|text| {
            // More can follow an error, such as a tooltip.
            let starts = |spoken: &&str| spoken.strip_prefix(text).is_some_and(is_sentence_end);
            !text.is_empty() && spoken.iter().any(starts)
        });
        if repeated {
            node.clear_live();
        }
    }
}

fn is_sentence_end(rest: &str) -> bool {
    !rest.starts_with(char::is_alphanumeric)
}

/// Collects the descriptions of the focused node and everything around it. Returns whether `node`
/// has the focus in it.
fn descriptions_to_focus<'a>(node: &'a SemanticNode, spoken: &mut Vec<&'a str>) -> bool {
    let found = node.focused
        || node
            .children
            .iter()
            .any(|child| descriptions_to_focus(child, spoken));
    if found {
        spoken.extend(node.description.as_deref());
    }
    found
}

/// A run of left-to-right text whose characters fill cells from the left edge of `rect`.
fn text_run(value: String, rect: tui_lipan::Rect, cell_pixels: [u32; 2]) -> Node {
    #[allow(clippy::cast_precision_loss)]
    let cell_w = cell_pixels[0].max(1) as f32;
    let mut lengths = Vec::with_capacity(value.len());
    let mut positions = Vec::with_capacity(value.len());
    let mut widths = Vec::with_capacity(value.len());
    let mut x_px = 0.0_f32;
    for ch in value.chars() {
        lengths.push(u8::try_from(ch.len_utf8()).unwrap_or(1));
        positions.push(x_px);
        #[allow(clippy::cast_precision_loss)]
        let width_px = ch.width().unwrap_or(0) as f32 * cell_w;
        widths.push(width_px);
        x_px += width_px;
    }

    let mut node = Node::new(Role::TextRun);
    node.set_value(value);
    node.set_text_direction(TextDirection::LeftToRight);
    node.set_character_lengths(lengths);
    node.set_character_positions(positions);
    node.set_character_widths(widths);
    node.set_bounds(cell_rect_to_pixels(rect, cell_pixels));
    node
}

/// Where line `line_idx` is when it is scrolled out of view, one row per line from the shown line
/// `shown_idx`. Anywhere inside the widget, a reader would take it for a visible line.
fn scrolled_line_rect(
    shown: tui_lipan::Rect,
    shown_idx: usize,
    line_idx: usize,
) -> tui_lipan::Rect {
    let rows = i16::try_from(line_idx.abs_diff(shown_idx)).unwrap_or(i16::MAX);
    let y = if line_idx < shown_idx {
        shown.y.saturating_sub(rows)
    } else {
        shown.y.saturating_add(rows)
    };
    tui_lipan::Rect { y, ..shown }
}

/// The `width` cells directly left of `line`, as far as `widget` reaches.
fn gutter_rect(line: tui_lipan::Rect, widget: tui_lipan::Rect, width: usize) -> tui_lipan::Rect {
    let width = i16::try_from(width).unwrap_or(i16::MAX);
    let x = line.x.saturating_sub(width).max(widget.x).min(line.x);
    tui_lipan::Rect {
        x,
        w: line.x.abs_diff(x),
        ..line
    }
}

fn apply_container_metadata(
    node: &mut Node,
    semantic: &SemanticNode,
    children: &[NodeId],
    built: &mut HashMap<NodeId, Node>,
) {
    let mut row_idx = 0usize;
    let mut max_cols = 0usize;
    let mut set_pos = 0usize;
    let mut active_descendant = None;

    for (child, &child_id) in semantic.children.iter().zip(children.iter()) {
        if let Some(child_node) = built.get_mut(&child_id) {
            match semantic.role {
                SemanticRole::Table if child.role == SemanticRole::Row => {
                    child_node.set_row_index(row_idx);
                    max_cols = max_cols.max(child.children.len());
                    row_idx += 1;
                }
                SemanticRole::Row
                    if matches!(child.role, SemanticRole::Cell | SemanticRole::ColumnHeader) =>
                {
                    child_node.set_column_index(set_pos);
                    set_pos += 1;
                }
                SemanticRole::List
                | SemanticRole::TabList
                | SemanticRole::Tree
                | SemanticRole::Menu => {
                    child_node.set_position_in_set(set_pos);
                    set_pos += 1;
                }
                _ => {}
            }
        }
        if child.selected == Some(true)
            && matches!(
                semantic.role,
                SemanticRole::List
                    | SemanticRole::Table
                    | SemanticRole::TabList
                    | SemanticRole::Tree
                    | SemanticRole::Menu
            )
        {
            active_descendant = Some(child_id);
        }
    }

    match semantic.role {
        SemanticRole::Table => {
            if row_idx > 0 {
                node.set_row_count(row_idx);
            }
            if max_cols > 0 {
                node.set_column_count(max_cols);
            }
        }
        SemanticRole::List | SemanticRole::TabList | SemanticRole::Tree | SemanticRole::Menu
            if set_pos > 0 =>
        {
            node.set_size_of_set(set_pos);
        }
        _ => {}
    }
    if let Some(active) = active_descendant {
        node.set_active_descendant(active);
    }
}

fn to_accesskit_position(
    pos: SemanticTextPosition,
    text: &SemanticText,
    run_ids: &[NodeId],
) -> Option<TextPosition> {
    let line = text.lines.get(pos.line)?;
    let &node = run_ids.get(pos.line)?;
    // AccessKit requires end-of-line positions on a line with a hard break to point AT the `\n`
    // character, which equals `line.text.chars().count()` (the exact upper bound here).
    let max_char = line.text.chars().count();
    Some(TextPosition {
        node,
        character_index: pos.character.min(max_char),
    })
}

fn map_role(semantic: &SemanticNode, parent_role: Option<SemanticRole>) -> Role {
    match semantic.role {
        SemanticRole::Application => Role::Application,
        SemanticRole::Text => Role::Label,
        SemanticRole::Heading => Role::Heading,
        SemanticRole::Button => Role::Button,
        SemanticRole::TextBox => {
            // Embedded controls retain sensitivity without exporting their editor text.
            if semantic.text.as_ref().is_some_and(|t| t.masked)
                || semantic.value.as_ref().is_some_and(|v| {
                    v.sensitivity == tui_lipan::automation::ValueSensitivity::Masked
                })
            {
                Role::PasswordInput
            } else {
                Role::TextInput
            }
        }
        SemanticRole::TextArea => Role::MultilineTextInput,
        SemanticRole::Checkbox => Role::CheckBox,
        SemanticRole::RadioGroup => Role::RadioGroup,
        SemanticRole::Radio => Role::RadioButton,
        SemanticRole::ComboBox => Role::ComboBox,
        SemanticRole::List => Role::ListBox,
        SemanticRole::ListItem => {
            if parent_role == Some(SemanticRole::List) {
                Role::ListBoxOption
            } else {
                Role::ListItem
            }
        }
        SemanticRole::Table => Role::Table,
        SemanticRole::Row => Role::Row,
        SemanticRole::ColumnHeader => Role::ColumnHeader,
        SemanticRole::Cell => Role::Cell,
        SemanticRole::TabList => Role::TabList,
        SemanticRole::Tab => Role::Tab,
        SemanticRole::Tree => Role::Tree,
        SemanticRole::TreeItem => Role::TreeItem,
        SemanticRole::Dialog => Role::Dialog,
        SemanticRole::Alert => Role::Alert,
        SemanticRole::ProgressBar => Role::ProgressIndicator,
        SemanticRole::Slider => Role::Slider,
        SemanticRole::SpinButton => Role::SpinButton,
        SemanticRole::ScrollView => {
            if semantic.text.is_some() {
                Role::Document
            } else {
                Role::ScrollView
            }
        }
        SemanticRole::Separator => Role::Splitter,
        SemanticRole::Status => Role::Status,
        SemanticRole::Link => Role::Link,
        SemanticRole::Terminal => Role::Terminal,
        SemanticRole::Image => Role::Image,
        SemanticRole::Menu => Role::Menu,
        SemanticRole::MenuItem => Role::MenuItem,
        SemanticRole::Toolbar => Role::Toolbar,
        SemanticRole::Group => Role::Group,
        _ => Role::GenericContainer,
    }
}

fn apply_identity_and_states(node: &mut Node, semantic: &SemanticNode, role: Role) {
    if let Some(name) = &semantic.name {
        if role == Role::Label {
            node.set_value(name.clone());
        } else {
            node.set_label(name.clone());
        }
    }
    let value = semantic
        .value
        .as_ref()
        .and_then(|value| value.text.as_ref());
    // Platforms read out an image's name and description. AT-SPI has no text value at all.
    let image_value = value.filter(|_| role == Role::Image);
    match (image_value, &semantic.description) {
        (Some(value), Some(description)) => node.set_description(format!("{value}. {description}")),
        (Some(text), None) | (None, Some(text)) => node.set_description(text.clone()),
        (None, None) => {}
    }
    if let Some(range) = semantic.range {
        if let Some(value) = range.value {
            node.set_numeric_value(value);
        }
        if let Some(min) = range.min {
            node.set_min_numeric_value(min);
        }
        if let Some(max) = range.max {
            node.set_max_numeric_value(max);
        }
        if let Some(step) = range.step {
            node.set_numeric_value_step(step);
        }
    } else if semantic.text.is_none()
        && !matches!(role, Role::Label | Role::Image)
        && let Some(value) = value
    {
        node.set_value(value.clone());
    }
    if let Some(checked) = semantic.checked {
        node.set_toggled(match checked {
            SemanticChecked::True => Toggled::True,
            SemanticChecked::Mixed => Toggled::Mixed,
            _ => Toggled::False,
        });
    }
    if let Some(selected) = semantic.selected
        && matches!(
            role,
            Role::Tab
                | Role::ListItem
                | Role::ListBoxOption
                | Role::Row
                | Role::TreeItem
                | Role::RadioButton
                | Role::MenuItem
        )
    {
        node.set_selected(selected);
    }
    if let Some(expanded) = semantic.expanded {
        node.set_expanded(expanded);
    }
    if let Some(level) = semantic.level {
        node.set_level(level);
    }
    if !semantic.enabled {
        node.set_disabled();
    }
    if semantic.read_only {
        node.set_read_only();
    }
    if semantic.invalid {
        node.set_invalid(Invalid::True);
    }
    if semantic.busy {
        node.set_busy();
    }
    if semantic.modal {
        node.set_modal();
    }
    match semantic.live {
        SemanticLive::Polite => node.set_live(Live::Polite),
        SemanticLive::Assertive => node.set_live(Live::Assertive),
        _ => {}
    }
    if matches!(role, Role::ScrollView | Role::Terminal) {
        node.set_clips_children();
    }
}

fn apply_actions(node: &mut Node, semantic: &SemanticNode) {
    if !semantic.enabled {
        return;
    }
    for &action in &semantic.actions {
        match action {
            SemanticAction::Click | SemanticAction::Toggle => node.add_action(Action::Click),
            SemanticAction::Focus => node.add_action(Action::Focus),
            SemanticAction::SetValue => {
                node.add_action(Action::SetValue);
                if matches!(
                    semantic.role,
                    SemanticRole::TextBox | SemanticRole::TextArea | SemanticRole::SpinButton
                ) {
                    node.add_action(Action::ReplaceSelectedText);
                }
            }
            SemanticAction::SetTextSelection => node.add_action(Action::SetTextSelection),
            SemanticAction::Increment => node.add_action(Action::Increment),
            SemanticAction::Decrement => node.add_action(Action::Decrement),
            SemanticAction::Expand => node.add_action(Action::Expand),
            SemanticAction::Collapse => node.add_action(Action::Collapse),
            SemanticAction::Scroll => {
                node.add_action(Action::ScrollUp);
                node.add_action(Action::ScrollDown);
                node.add_action(Action::ScrollLeft);
                node.add_action(Action::ScrollRight);
            }
            _ => {}
        }
    }
}

fn cell_rect_to_pixels(rect: tui_lipan::Rect, cell_pixels: [u32; 2]) -> Rect {
    let cw = f64::from(cell_pixels[0].max(1));
    let ch = f64::from(cell_pixels[1].max(1));
    let x0 = f64::from(rect.x) * cw;
    let y0 = f64::from(rect.y) * ch;
    let x1 = x0 + f64::from(rect.w) * cw;
    let y1 = y0 + f64::from(rect.h) * ch;
    Rect::new(x0, y0, x1, y1)
}

/// Emits nodes in pre-order from `root` so initial `TreeUpdate`s are deterministic.
fn ordered_nodes(map: &HashMap<NodeId, Node>, root: NodeId) -> Vec<(NodeId, Node)> {
    let mut out = Vec::with_capacity(map.len());
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(node) = map.get(&id) {
            for &child in node.children().iter().rev() {
                stack.push(child);
            }
            out.push((id, node.clone()));
        }
    }
    out
}

/// Per-window AccessKit adapter coupled to a `winit` window.
///
/// Inactive until the platform requests the initial tree; while inactive, updating accessibility
/// does zero semantic projection and emits nothing.
///
/// On Linux, `accesskit_unix` is created lazily only once `org.a11y.Status.IsEnabled` reports
/// `true` on the session bus (watched via `zbus 6` with zero idle wakeups). This avoids spawning
/// `accesskit_unix`'s `zbus 5` / `blocking` thread pool when accessibility is disabled.
pub(crate) struct AccessibilityAdapter {
    adapter: Option<Adapter>,
    #[cfg(all(unix, not(target_os = "macos")))]
    status_watcher: Option<linux_status::A11yStatusWatcher>,
    #[cfg(all(unix, not(target_os = "macos")))]
    focused: bool,
    tree: AccessibilityTree,
    active: bool,
    needs_initial_tree: bool,
}

impl AccessibilityAdapter {
    /// Creates an adapter for an initially hidden `winit` window.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub(crate) fn new(
        _event_loop: &ActiveEventLoop,
        window: &Window,
        proxy: EventLoopProxy<LoopEvent>,
    ) -> Self {
        let status_watcher = linux_status::A11yStatusWatcher::start(proxy);
        Self {
            adapter: None,
            status_watcher: Some(status_watcher),
            focused: window.has_focus(),
            tree: AccessibilityTree::new(),
            active: false,
            needs_initial_tree: false,
        }
    }

    /// Creates an adapter for an initially hidden `winit` window.
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    pub(crate) fn new(
        event_loop: &ActiveEventLoop,
        window: &Window,
        proxy: EventLoopProxy<LoopEvent>,
    ) -> Self {
        let adapter = Adapter::with_event_loop_proxy(event_loop, window, proxy);
        Self {
            adapter: Some(adapter),
            tree: AccessibilityTree::new(),
            active: false,
            needs_initial_tree: false,
        }
    }

    /// Instantiates the Linux `accesskit_winit` adapter once `org.a11y.Status.IsEnabled` is true
    /// and replays current window bounds and focus state.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub(crate) fn activate_platform_adapter(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: &Window,
        proxy: EventLoopProxy<LoopEvent>,
    ) {
        if self.adapter.is_some() {
            return;
        }
        self.status_watcher = None;
        let mut adapter = Adapter::with_event_loop_proxy(event_loop, window, proxy);
        let resize_event = WindowEvent::Resized(window.inner_size());
        adapter.process_event(window, &resize_event);
        let focus_event = WindowEvent::Focused(self.focused);
        adapter.process_event(window, &focus_event);
        self.adapter = Some(adapter);
    }

    pub(crate) fn process_window_event(&mut self, window: &Window, event: &WindowEvent) {
        #[cfg(all(unix, not(target_os = "macos")))]
        if let WindowEvent::Focused(focused) = *event {
            self.focused = focused;
        }
        if let Some(adapter) = &mut self.adapter {
            adapter.process_event(window, event);
        }
    }

    pub(crate) fn on_initial_tree_requested(&mut self) {
        self.active = true;
        self.needs_initial_tree = true;
        self.tree.reset();
    }

    pub(crate) fn on_deactivated(&mut self) {
        self.active = false;
        self.needs_initial_tree = false;
        self.tree.reset();
    }

    pub(crate) fn translate_action(&self, request: &ActionRequest) -> Option<HostSemanticAction> {
        self.tree.translate_action(request)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn needs_initial_tree(&self) -> bool {
        self.needs_initial_tree
    }

    pub(crate) fn update(
        &mut self,
        semantic: &SemanticTree,
        title: &str,
        cell_pixels: [u32; 2],
        viewport: Viewport,
    ) {
        if !self.active {
            return;
        }
        let Some(adapter) = &mut self.adapter else {
            return;
        };
        let tree = &mut self.tree;
        let needs_initial = &mut self.needs_initial_tree;
        // `update_if_active` only runs its closure when the platform adapter is active or pending.
        let mut update = tree.build_update(
            semantic,
            title,
            cell_pixels,
            viewport.physical_size,
            viewport.content_origin(),
        );
        *needs_initial = false;
        if let Some(tree_update) = update.take() {
            adapter.update_if_active(|| tree_update);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux_status {
    use std::collections::HashMap;
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Poll, Waker as TaskWaker};
    use std::thread::{self, JoinHandle};

    use winit::event_loop::EventLoopProxy;
    use zbus::export::futures_core::Stream;
    use zbus::{Connection, OwnedVariant, Proxy};

    use crate::host::LoopEvent;

    const A11Y_SERVICE: &str = "org.a11y.Bus";
    const A11Y_PATH: &str = "/org/a11y/bus";
    const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
    const STATUS_INTERFACE: &str = "org.a11y.Status";
    const IS_ENABLED_PROPERTY: &str = "IsEnabled";

    struct StopSignal {
        stopped: AtomicBool,
        waker: Mutex<Option<TaskWaker>>,
    }

    impl StopSignal {
        fn new() -> Self {
            Self {
                stopped: AtomicBool::new(false),
                waker: Mutex::new(None),
            }
        }

        fn is_stopped(&self) -> bool {
            self.stopped.load(Ordering::Acquire)
        }

        fn register(&self, waker: &TaskWaker) {
            if let Ok(mut slot) = self.waker.lock() {
                *slot = Some(waker.clone());
            }
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
            if let Ok(mut slot) = self.waker.lock()
                && let Some(waker) = slot.take()
            {
                waker.wake();
            }
        }
    }

    /// Watches `org.a11y.Status.IsEnabled` off-thread using `zbus 6` (zero idle wakeups).
    pub(super) struct A11yStatusWatcher {
        stop: Arc<StopSignal>,
        thread: Option<JoinHandle<()>>,
    }

    impl A11yStatusWatcher {
        pub(super) fn start(proxy: EventLoopProxy<LoopEvent>) -> Self {
            let stop = Arc::new(StopSignal::new());
            if std::env::var("NO_AT_BRIDGE").as_deref() == Ok("1") {
                return Self { stop, thread: None };
            }
            let stop_thread = Arc::clone(&stop);
            let thread = thread::Builder::new()
                .name(String::from("a11y-status-watcher"))
                .spawn(move || {
                    let _ = zbus::block_on(watch_a11y_status(proxy, stop_thread));
                })
                .ok();
            Self { stop, thread }
        }
    }

    impl Drop for A11yStatusWatcher {
        fn drop(&mut self) {
            self.stop.stop();
            // Do not join synchronously on the event-loop thread if D-Bus is still connecting.
            let _ = self.thread.take();
        }
    }

    async fn watch_a11y_status(
        loop_proxy: EventLoopProxy<LoopEvent>,
        stop: Arc<StopSignal>,
    ) -> zbus::Result<()> {
        if stop.is_stopped() {
            return Ok(());
        }
        let connection = Connection::session().await?;
        if stop.is_stopped() {
            return Ok(());
        }
        let props = Proxy::new(&connection, A11Y_SERVICE, A11Y_PATH, PROPERTIES_INTERFACE).await?;

        // Subscribe before reading so a toggle between the initial read and watch is not missed.
        let mut signals = props
            .receive_signal_with_args("PropertiesChanged", &[(0, STATUS_INTERFACE)])
            .await?;

        if read_is_enabled(&props).await {
            let _ = loop_proxy.send_event(LoopEvent::EnableAccessibility);
            return Ok(());
        }

        loop {
            let next = poll_fn(|cx| {
                if stop.is_stopped() {
                    return Poll::Ready(None);
                }
                stop.register(cx.waker());
                if stop.is_stopped() {
                    return Poll::Ready(None);
                }
                Pin::new(&mut signals).poll_next(cx)
            })
            .await;

            let Some(message) = next else {
                break;
            };
            if let Ok((_, changed, _)) =
                message
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                && let Some(value) = changed.get(IS_ENABLED_PROPERTY)
                && bool::try_from(value.clone()).unwrap_or(false)
            {
                let _ = loop_proxy.send_event(LoopEvent::EnableAccessibility);
                break;
            }
        }
        Ok(())
    }

    async fn read_is_enabled(props: &Proxy<'_>) -> bool {
        props
            .call::<_, _, OwnedVariant>("Get", &(STATUS_INTERFACE, IS_ENABLED_PROPERTY))
            .await
            .ok()
            .and_then(|value| bool::try_from(value).ok())
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use accesskit_consumer::{FilterResult, NodeRef, Tree as ConsumerTree, TreeChangeHandler};
    use tui_lipan::Mockup;
    use tui_lipan::host::{HostEvent, HostProfile, HostedApp, PixelSize, PresentOutcome, Wait};
    use tui_lipan::prelude::*;

    use super::*;

    struct NoopHandler;
    impl TreeChangeHandler for NoopHandler {
        fn node_added(&mut self, _: &NodeRef) {}
        fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
        fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
        fn node_removed(&mut self, _: &NodeRef) {}
    }

    fn find_consumer_node<'a>(
        node: NodeRef<'a>,
        pred: &impl Fn(&NodeRef<'a>) -> bool,
    ) -> Option<NodeRef<'a>> {
        if pred(&node) {
            return Some(node);
        }
        for child in node.children() {
            if let Some(found) = find_consumer_node(child, pred) {
                return Some(found);
            }
        }
        None
    }

    #[derive(Default)]
    struct State {
        text: String,
        checked: bool,
        volume: f64,
        alert: Option<String>,
    }

    enum Msg {
        Toggle,
        ShowAlert(String),
    }

    struct SampleApp;
    impl Component for SampleApp {
        type Message = Msg;
        type Properties = ();
        type State = State;

        fn create_state(&self, (): &()) -> State {
            State {
                text: String::from("hello\nworld"),
                checked: false,
                volume: 40.0,
                alert: None,
            }
        }

        fn update(&mut self, msg: Msg, ctx: &mut Context<Self>) -> Update {
            match msg {
                Msg::Toggle => ctx.state.checked = !ctx.state.checked,
                Msg::ShowAlert(msg) => ctx.state.alert = Some(msg),
            }
            Update::full()
        }

        fn view(&self, ctx: &Context<Self>) -> Element {
            let mut root = VStack::new()
                .child(
                    TextArea::new(ctx.state.text.clone())
                        .cursor(8)
                        .anchor(Some(6))
                        .placeholder("Editor")
                        .on_change(Callback::new(|_| {})),
                )
                .child(
                    Checkbox::new(ctx.state.checked)
                        .label("Enable")
                        .on_toggle(ctx.link().callback(|_| Msg::Toggle)),
                )
                .child(
                    Slider::new(ctx.state.volume)
                        .min(0.0)
                        .max(100.0)
                        .step(5.0)
                        .label("Volume")
                        .on_change(Callback::new(|_| {})),
                )
                .child(
                    Button::new("Submit").on_click(
                        ctx.link()
                            .callback(|_| Msg::ShowAlert(String::from("Saved"))),
                    ),
                );
            if let Some(alert) = &ctx.state.alert {
                root = root.child(
                    Element::from(Text::new(alert.clone())).semantic_live(SemanticLive::Assertive),
                );
            }
            root.into()
        }
    }

    fn pump_hosted<C: Component>(app: &mut HostedApp<C>) {
        while app.advance().expect("advance") == Wait::Now {
            if let Some(frame) = app.frame().expect("frame") {
                let gen_id = frame.generation;
                drop(frame);
                app.presented(gen_id, PresentOutcome::Presented);
            }
        }
    }

    #[test]
    fn incremental_updates_emit_nothing_when_unchanged_and_validate_in_accesskit_consumer() {
        let mut app = HostedApp::new(
            App::new().focus_policy(tui_lipan::FocusPolicy::Auto),
            SampleApp,
            (),
            HostProfile::new(
                80,
                24,
                PixelSize {
                    width: 10,
                    height: 20,
                },
            ),
            (),
        )
        .expect("hosted app");
        pump_hosted(&mut app);

        let mut builder = AccessibilityTree::new();
        let initial = builder
            .build_update(&app.semantics(), "Demo", [10, 20], [800, 480], [0, 0])
            .expect("initial tree");
        assert!(initial.tree.is_some());
        let initial_count = initial.nodes.len();
        assert!(initial_count > 4);

        let mut consumer = ConsumerTree::new(initial, true);

        // Unchanged frame must emit nothing.
        assert!(
            builder
                .build_update(&app.semantics(), "Demo", [10, 20], [800, 480], [0, 0])
                .is_none()
        );
        assert_eq!(builder.last_changed_node_count(), 0);

        // Verify multiline text + caret/selection in accesskit_consumer.
        let editor = find_consumer_node(consumer.state().root(), &|n| {
            n.role() == Role::MultilineTextInput
        })
        .expect("multiline text input");
        assert_eq!(editor.label().as_deref(), Some("Editor"));
        let sel = editor.text_selection().expect("text selection");
        assert_eq!(sel.text(), "wo");
        let doc = editor.document_range();
        assert_eq!(doc.text(), "hello\nworld");

        // Mutate only the checkbox via a real semantic action: incremental update only touches it.
        let check_id = app
            .semantics()
            .nodes()
            .find(|n| n.role == SemanticRole::Checkbox)
            .expect("checkbox")
            .id;
        app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
            check_id,
            HostSemanticActionKind::Activate,
        )));
        pump_hosted(&mut app);
        let diff = builder
            .build_update(&app.semantics(), "Demo", [10, 20], [800, 480], [0, 0])
            .expect("checkbox diff");
        assert!(diff.tree.is_none());
        assert_eq!(diff.nodes.len(), 1);
        assert_eq!(diff.nodes[0].1.role(), Role::CheckBox);
        assert_eq!(diff.nodes[0].1.toggled(), Some(Toggled::True));
        consumer.update_and_process_changes(diff, &mut NoopHandler);

        // Activate Submit to show live-region alert and verify live politeness propagates.
        let btn_id = app
            .semantics()
            .nodes()
            .find(|n| n.role == SemanticRole::Button)
            .expect("button")
            .id;
        app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
            btn_id,
            HostSemanticActionKind::Activate,
        )));
        pump_hosted(&mut app);
        let alert_diff = builder
            .build_update(&app.semantics(), "Demo", [10, 20], [800, 480], [0, 0])
            .expect("alert diff");
        consumer.update_and_process_changes(alert_diff, &mut NoopHandler);
        let live_node = find_consumer_node(consumer.state().root(), &|n| {
            n.value().as_deref() == Some("Saved")
        })
        .expect("live alert");
        assert_eq!(live_node.live(), Live::Assertive);
    }

    /// Records what a platform adapter would announce: a live node it shows, added or renamed.
    #[derive(Default)]
    struct Announcements(Vec<String>);
    impl TreeChangeHandler for Announcements {
        fn node_added(&mut self, node: &NodeRef) {
            self.record(None, node);
        }
        fn node_updated(&mut self, old: &NodeRef, new: &NodeRef) {
            self.record(Some(old), new);
        }
        fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
        fn node_removed(&mut self, _: &NodeRef) {}
    }
    impl Announcements {
        fn record(&mut self, old: Option<&NodeRef>, new: &NodeRef) {
            let shown =
                accesskit_consumer::common_filter(new) == accesskit_consumer::FilterResult::Include;
            if shown
                && new.live() != Live::Off
                && let Some(label) = new.label()
                && old.and_then(NodeRef::label).as_deref() != Some(label.as_str())
            {
                self.0.push(label);
            }
        }
    }

    struct Announcer;
    impl Component for Announcer {
        type Message = ();
        type Properties = ();
        type State = u8;

        fn create_state(&self, (): &()) -> u8 {
            0
        }

        fn on_key(&mut self, _: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
            ctx.state += 1;
            let message = format!("Copied {} lines", ctx.state);
            ctx.announce(message, SemanticLive::Polite);
            KeyUpdate::handled(Update::none())
        }

        fn update(&mut self, (): (), _: &mut Context<Self>) -> Update {
            Update::none()
        }

        fn view(&self, _: &Context<Self>) -> Element {
            Text::new("body").into()
        }
    }

    /// An announcement occupies no cells and draws no frame, yet assistive technology hears it.
    #[test]
    fn announcements_reach_assistive_technology() {
        let profile = HostProfile::new(
            20,
            4,
            PixelSize {
                width: 10,
                height: 20,
            },
        );
        let mut app = HostedApp::new(App::new(), Announcer, (), profile, ()).expect("hosted app");
        pump_hosted(&mut app);
        let mut builder = AccessibilityTree::new();
        let initial = builder
            .build_update(&app.semantics(), "Demo", [10, 20], [200, 80], [0, 0])
            .expect("initial tree");
        let mut consumer = ConsumerTree::new(initial, true);
        let mut heard = Announcements::default();

        for expected in ["Copied 1 lines", "Copied 2 lines"] {
            app.dispatch(HostEvent::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyMods::NONE,
            )));
            pump_hosted(&mut app);
            assert!(app.take_semantics_changed());
            let diff = builder
                .build_update(&app.semantics(), "Demo", [10, 20], [200, 80], [0, 0])
                .expect("announcement diff");
            consumer.update_and_process_changes(diff, &mut heard);
            assert_eq!(heard.0.last().map(String::as_str), Some(expected));
        }
        assert_eq!(heard.0.len(), 2);
    }

    /// Hosts a view that never changes on 40×8 cells of 10×20 pixels.
    fn hosted_view(view: impl Into<Element>) -> HostedApp<impl Component> {
        let view = view.into();
        let cell = PixelSize {
            width: 10,
            height: 20,
        };
        let profile = HostProfile::new(40, 8, cell);
        let root = Mockup::new(move || view.clone());
        let mut app = HostedApp::new(App::new(), root, (), profile, ()).expect("hosted app");
        pump_hosted(&mut app);
        app
    }

    fn view_update(builder: &mut AccessibilityTree, app: &HostedApp<impl Component>) -> TreeUpdate {
        builder
            .build_update(&app.semantics(), "Demo", [10, 20], [400, 160], [0, 0])
            .expect("tree update")
    }

    #[test]
    fn a_chart_summary_describes_its_image() {
        let app = hosted_view(Chart::new().series([ChartSeries::new("Load", [1.0, 3.0])]));
        let update = view_update(&mut AccessibilityTree::new(), &app);
        let consumer = ConsumerTree::new(update, true);
        let image = find_consumer_node(consumer.state().root(), &|n| n.role() == Role::Image)
            .expect("chart");
        assert_eq!(image.label().as_deref(), Some("Chart"));
        let summary = image.description().expect("summary");
        assert!(summary.contains("Load: latest 3"), "{summary}");
    }

    #[test]
    fn a_number_input_is_an_editable_spin_button_with_its_limits() {
        let app = hosted_view(
            NumberInput::new(7.0)
                .min(0.0)
                .step(0.5)
                .on_change(Callback::new(|_| {})),
        );
        let update = view_update(&mut AccessibilityTree::new(), &app);
        let consumer = ConsumerTree::new(update, true);
        let number = find_consumer_node(consumer.state().root(), &|n| n.role() == Role::SpinButton)
            .expect("number input");
        assert_eq!(number.numeric_value(), Some(7.0));
        assert_eq!(number.min_numeric_value(), Some(0.0));
        assert_eq!(number.max_numeric_value(), None);
        assert_eq!(number.numeric_value_step(), Some(0.5));
        assert_eq!(number.document_range().text(), "7");
        for action in [
            Action::Increment,
            Action::Decrement,
            Action::SetValue,
            Action::ReplaceSelectedText,
        ] {
            assert!(
                number.supports_action(action, &|_| FilterResult::Include),
                "{action:?}"
            );
        }
    }

    /// Orca speaks a changed description of what has focus, and the live error text says the same.
    #[test]
    fn an_error_is_said_once_wherever_the_focus_is() {
        for focused in [true, false] {
            let input = Input::new("a").on_change(Callback::new(|_| {}));
            let send = Button::new("Send").on_click(Callback::new(|_| {}));
            let field = Field::new("Email").error(Some("No at sign")).child(input);
            let field = Element::from(field);
            let mut app = hosted_view(if focused {
                VStack::new().child(field).child(send)
            } else {
                VStack::new().child(send).child(field)
            });
            app.dispatch(HostEvent::Key(KeyEvent::new(KeyCode::Tab, KeyMods::NONE)));
            pump_hosted(&mut app);
            let update = view_update(&mut AccessibilityTree::new(), &app);
            let consumer = ConsumerTree::new(update, true);
            let root = consumer.state().root();
            let input = find_consumer_node(root, &|n| n.role() == Role::TextInput).expect("input");
            assert_eq!(input.is_focused(), focused);
            assert_eq!(input.description().as_deref(), Some("No at sign"));
            let error = find_consumer_node(root, &|n| n.value().as_deref() == Some("No at sign"))
                .expect("error text");
            let silent = focused && READER_SPEAKS_DESCRIPTIONS;
            assert_eq!(error.live() == Live::Off, silent, "focused: {focused}");
        }
    }

    /// Orca reads every line that overlaps the widget as if it were on screen.
    #[test]
    fn lines_scrolled_out_of_view_lie_outside_the_widget() {
        let text: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        let app = hosted_view(TextArea::new(text.join("\n")));
        let update = view_update(&mut AccessibilityTree::new(), &app);
        let consumer = ConsumerTree::new(update, true);
        let area = find_consumer_node(consumer.state().root(), &|n| {
            n.role() == Role::MultilineTextInput
        })
        .expect("text area");
        let area_bounds = area.bounding_box().expect("bounds");
        let mut line = area.document_range().start();
        let mut visible = Vec::new();
        while !line.is_document_end() {
            let mut range = line.to_degenerate_range();
            line = line.forward_to_line_end();
            range.set_end(line);
            let rect = range.bounding_boxes()[0];
            if !rect.intersect(area_bounds).is_empty() {
                visible.push(range.text().trim_end().to_owned());
            }
            line = line.biased_to_start();
        }
        // The view is 8 rows high.
        assert_eq!(visible.len(), 8);
        assert_eq!(visible[7], "line 8");
    }

    /// A reader moving by line hears the sign in the gutter, and positions still count the
    /// characters of the line alone.
    #[test]
    fn diff_markers_are_read_with_their_line_and_shift_no_position() {
        let mut app = hosted_view(
            DiffView::new()
                .before("one\ntwo\n")
                .after("one\nTWO\n")
                .mode(DiffViewMode::Unified),
        );
        let mut builder = AccessibilityTree::new();
        let mut consumer = ConsumerTree::new(view_update(&mut builder, &app), true);
        let is_pane = |n: &NodeRef| n.role() == Role::MultilineTextInput;

        let pane = find_consumer_node(consumer.state().root(), &is_pane).expect("diff pane");
        let mut heard = Vec::new();
        let mut line = pane.document_range().start();
        while !line.is_document_end() {
            let mut range = line.to_degenerate_range();
            line = line.forward_to_line_end();
            range.set_end(line);
            heard.push(range.text());
            line = line.biased_to_start();
        }
        assert_eq!(heard, ["1 one\n", "2 - two\n", "2 + TWO"]);

        // Select from the marker of the removed line to the end of "tw".
        let pane_id = app
            .semantics()
            .nodes()
            .find(|n| n.role == SemanticRole::TextArea)
            .expect("diff pane")
            .id;
        let id = |key: NodeKey| *builder.key_to_id.get(&key).expect("node");
        let request = ActionRequest {
            action: Action::SetTextSelection,
            target_tree: TreeId::ROOT,
            target_node: id(NodeKey::Semantic(pane_id)),
            data: Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition {
                    node: id(NodeKey::TextMarker(pane_id, 1)),
                    character_index: 1,
                },
                focus: TextPosition {
                    node: id(NodeKey::TextRun(pane_id, 1)),
                    character_index: 2,
                },
            })),
        };
        let action = builder.translate_action(&request).expect("translated");
        // "one\n" is 4 characters.
        assert_eq!(
            action.kind,
            HostSemanticActionKind::SetTextSelection {
                anchor: 4,
                focus: 6,
            }
        );

        app.dispatch(HostEvent::SemanticAction(action));
        pump_hosted(&mut app);
        let diff = view_update(&mut builder, &app);
        consumer.update_and_process_changes(diff, &mut NoopHandler);
        let pane = find_consumer_node(consumer.state().root(), &is_pane).expect("diff pane");
        let selection = pane.text_selection().expect("selection");
        assert_eq!(selection.text(), "tw");
        let bounds = app
            .semantics()
            .nodes()
            .find_map(|n| n.text.as_ref()?.lines[1].bounds)
            .expect("line bounds");
        let left = f64::from(bounds.x) * 10.0;
        let top = f64::from(bounds.y) * 20.0;
        assert_eq!(
            selection.bounding_boxes(),
            [accesskit::Rect::new(left, top, left + 20.0, top + 20.0)]
        );
    }

    #[test]
    fn action_requests_translate_back_including_multiline_text_selection() {
        let mut app = HostedApp::new(
            App::new(),
            SampleApp,
            (),
            HostProfile::new(
                80,
                24,
                PixelSize {
                    width: 10,
                    height: 20,
                },
            ),
            (),
        )
        .expect("hosted app");
        pump_hosted(&mut app);
        let sem = app.semantics();

        let mut builder = AccessibilityTree::new();
        let initial = builder
            .build_update(&sem, "Demo", [10, 20], [800, 480], [0, 0])
            .expect("initial");

        let editor_sem = sem
            .nodes()
            .find(|n| n.role == SemanticRole::TextArea)
            .expect("editor");
        let run0 = *builder
            .key_to_id
            .get(&NodeKey::TextRun(editor_sem.id, 0))
            .expect("run 0");
        let run1 = *builder
            .key_to_id
            .get(&NodeKey::TextRun(editor_sem.id, 1))
            .expect("run 1");

        let req = ActionRequest {
            action: Action::SetTextSelection,
            target_tree: TreeId::ROOT,
            target_node: *builder
                .key_to_id
                .get(&NodeKey::Semantic(editor_sem.id))
                .expect("editor id"),
            data: Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition {
                    node: run0,
                    character_index: 2,
                },
                focus: TextPosition {
                    node: run1,
                    character_index: 3,
                },
            })),
        };
        let translated = builder.translate_action(&req).expect("translated");
        // "hello\n" is 6 chars, so line 1 char 3 is flat char 9.
        assert_eq!(
            translated,
            HostSemanticAction::new(
                editor_sem.id,
                HostSemanticActionKind::SetTextSelection {
                    anchor: 2,
                    focus: 9,
                }
            )
        );

        let slider_id = initial
            .nodes
            .iter()
            .find(|(_, n)| n.role() == Role::Slider)
            .map(|(id, _)| *id)
            .expect("slider");
        let set_num = builder
            .translate_action(&ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: slider_id,
                data: Some(ActionData::NumericValue(75.0)),
            })
            .expect("set numeric");
        assert!(matches!(
            set_num.kind,
            HostSemanticActionKind::SetNumericValue(v) if (v - 75.0).abs() < f64::EPSILON
        ));
    }
}
