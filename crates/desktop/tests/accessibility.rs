//! End-to-end accessibility tree snapshot and action-routing tests covering the gallery archetypes:
//! forms, list, table, tabs, and terminal pane.

#![allow(clippy::expect_used)]

use std::cell::RefCell;
use std::rc::Rc;

use tui_lipan::automation::{SemanticLive, SemanticRole};
use tui_lipan::host::{
    HostEvent, HostProfile, HostSemanticAction, HostSemanticActionKind, HostedApp, PixelSize,
    PresentOutcome, Wait,
};
use tui_lipan::prelude::*;
use tui_lipan_desktop_window::AccessibilityTree;

const CELL: PixelSize = PixelSize {
    width: 10,
    height: 20,
};

fn pump<C: Component>(app: &mut HostedApp<C>) {
    while app.advance().expect("advance") == Wait::Now {
        if let Some(frame) = app.frame().expect("frame") {
            let gen_id = frame.generation;
            drop(frame);
            app.presented(gen_id, PresentOutcome::Presented);
        }
    }
}

fn new_hosted<C: Component<Properties = ()>>(component: C) -> HostedApp<C> {
    let mut app = HostedApp::new(
        App::new().focus_policy(tui_lipan::FocusPolicy::Auto),
        component,
        (),
        HostProfile::new(80, 24, CELL),
        (),
    )
    .expect("hosted app");
    pump(&mut app);
    app
}

#[derive(Default)]
struct FormState {
    username: String,
    password: String,
    notes: String,
    newsletter: bool,
    plan: usize,
    volume: f64,
    submitted: bool,
}

enum FormMsg {
    Username(String),
    Password(String),
    Notes(String),
    Newsletter(bool),
    Plan(usize),
    Volume(f64),
    Submit,
}

struct FormsGallery;

impl Component for FormsGallery {
    type Message = FormMsg;
    type Properties = ();
    type State = FormState;

    fn create_state(&self, (): &()) -> FormState {
        FormState {
            username: String::from("ada"),
            password: String::from("secret"),
            notes: String::from("first\nsecond"),
            newsletter: false,
            plan: 0,
            volume: 50.0,
            submitted: false,
        }
    }

    fn update(&mut self, msg: FormMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            FormMsg::Username(v) => ctx.state.username = v,
            FormMsg::Password(v) => ctx.state.password = v,
            FormMsg::Notes(v) => ctx.state.notes = v,
            FormMsg::Newsletter(v) => ctx.state.newsletter = v,
            FormMsg::Plan(v) => ctx.state.plan = v,
            FormMsg::Volume(v) => ctx.state.volume = v,
            FormMsg::Submit => ctx.state.submitted = true,
        }
        Update::full()
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let mut stack = VStack::new()
            .child(
                Input::new(ctx.state.username.clone())
                    .placeholder("Username")
                    .on_change(
                        ctx.link()
                            .callback(|e: InputEvent| FormMsg::Username(e.value.to_string())),
                    ),
            )
            .child(
                Input::new(ctx.state.password.clone())
                    .mask(Some('*'))
                    .placeholder("Password")
                    .on_change(
                        ctx.link()
                            .callback(|e: InputEvent| FormMsg::Password(e.value.to_string())),
                    ),
            )
            .child(
                TextArea::new(ctx.state.notes.clone())
                    .placeholder("Notes")
                    .on_change(
                        ctx.link()
                            .callback(|e: TextAreaEvent| FormMsg::Notes(e.value.to_string())),
                    ),
            )
            .child(
                Checkbox::new(ctx.state.newsletter)
                    .label("Newsletter")
                    .on_toggle(
                        ctx.link()
                            .callback(|e: CheckboxEvent| FormMsg::Newsletter(e.state.is_checked())),
                    ),
            )
            .child(
                Radio::new(["Free", "Pro"])
                    .selected(ctx.state.plan)
                    .on_select(ctx.link().callback(|e: RadioEvent| FormMsg::Plan(e.index))),
            )
            .child(
                Slider::new(ctx.state.volume)
                    .min(0.0)
                    .max(100.0)
                    .step(10.0)
                    .label("Volume")
                    .on_change(ctx.link().callback(FormMsg::Volume)),
            )
            .child(Button::new("Submit").on_click(ctx.link().callback(|_| FormMsg::Submit)));
        if ctx.state.submitted {
            stack = stack
                .child(Element::from(Text::new("Form saved")).semantic_live(SemanticLive::Polite));
        }
        stack.into()
    }
}

struct CollectionsState {
    item: usize,
    row: usize,
    tab: usize,
}

enum CollectionsMsg {
    Item(usize),
    Row(usize),
    Tab(usize),
}

struct CollectionsGallery;

impl Component for CollectionsGallery {
    type Message = CollectionsMsg;
    type Properties = ();
    type State = CollectionsState;

    fn create_state(&self, (): &()) -> CollectionsState {
        CollectionsState {
            item: 0,
            row: 0,
            tab: 0,
        }
    }

    fn update(&mut self, msg: CollectionsMsg, ctx: &mut Context<Self>) -> Update {
        match msg {
            CollectionsMsg::Item(i) => ctx.state.item = i,
            CollectionsMsg::Row(r) => ctx.state.row = r,
            CollectionsMsg::Tab(t) => ctx.state.tab = t,
        }
        Update::full()
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        VStack::new()
            .child(
                Tabs::new()
                    .tabs([Tab::new("Overview"), Tab::new("Details")])
                    .selected(ctx.state.tab)
                    .on_select(
                        ctx.link()
                            .callback(|e: TabsEvent| CollectionsMsg::Tab(e.index)),
                    ),
            )
            .child(
                List::new()
                    .title("Services")
                    .items([ListItem::new("api"), ListItem::new("worker")])
                    .selected(ctx.state.item)
                    .on_select(
                        ctx.link()
                            .callback(|e: ListEvent| CollectionsMsg::Item(e.index)),
                    ),
            )
            .child(
                Table::new()
                    .header(TableRow::new(["Host", "Status"]))
                    .rows([
                        TableRow::new(["node-1", "up"]),
                        TableRow::new(["node-2", "drain"]),
                    ])
                    .selected(ctx.state.row)
                    .on_select(
                        ctx.link()
                            .callback(|e: TableEvent| CollectionsMsg::Row(e.index)),
                    ),
            )
            .into()
    }
}

struct TerminalGallery {
    screen: Rc<RefCell<tui_lipan::TerminalScreen>>,
}

impl Component for TerminalGallery {
    type Message = ();
    type Properties = ();
    type State = ();

    fn create_state(&self, (): &()) {}

    fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
        Update::none()
    }

    fn view(&self, _ctx: &Context<Self>) -> Element {
        Terminal::new()
            .border(false)
            .screen(self.screen.clone())
            .into()
    }
}

#[test]
fn forms_accessibility_tree_snapshot_and_round_trip_actions() {
    let mut app = new_hosted(FormsGallery);
    let mut a11y = AccessibilityTree::new();
    assert!(a11y.sync(&app.semantics(), "Forms", [10, 20], [800, 480]));
    let snap = a11y.format_snapshot();
    assert!(snap.contains("Window label=\"Forms\""), "{snap}");
    assert!(snap.contains("TextInput label=\"Username\""), "{snap}");
    assert!(snap.contains("TextRun value=\"ada\""), "{snap}");
    assert!(snap.contains("PasswordInput label=\"Password\""), "{snap}");
    assert!(snap.contains("TextRun value=\"******\""), "{snap}");
    assert!(
        !snap.contains("secret"),
        "masked password must never leak: {snap}"
    );
    assert!(
        snap.contains("MultilineTextInput label=\"Notes\""),
        "{snap}"
    );
    assert!(
        snap.contains("CheckBox label=\"Newsletter\" toggled=False"),
        "{snap}"
    );
    assert!(snap.contains("RadioGroup"), "{snap}");
    assert!(snap.contains("RadioButton label=\"Free\""), "{snap}");
    assert!(snap.contains("Slider label=\"Volume\" num=50"), "{snap}");
    assert!(snap.contains("Button label=\"Submit\""), "{snap}");

    assert!(!a11y.sync(&app.semantics(), "Forms", [10, 20], [800, 480]));

    let sem = app.semantics();
    let user_id = sem
        .nodes()
        .find(|n| n.name.as_deref() == Some("Username"))
        .expect("username")
        .id;
    let submit_id = sem
        .nodes()
        .find(|n| n.role == SemanticRole::Button && n.name.as_deref() == Some("Submit"))
        .expect("submit")
        .id;
    app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
        user_id,
        HostSemanticActionKind::SetTextValue(String::from("grace")),
    )));
    app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
        submit_id,
        HostSemanticActionKind::Activate,
    )));
    pump(&mut app);

    assert!(a11y.sync(&app.semantics(), "Forms", [10, 20], [800, 480]));
    let after = a11y.format_snapshot();
    assert!(after.contains("TextRun value=\"grace\""), "{after}");
    assert!(
        after.contains("Label value=\"Form saved\" live=Polite"),
        "{after}"
    );
}

#[test]
fn list_table_and_tabs_accessibility_trees() {
    let mut app = new_hosted(CollectionsGallery);
    let mut a11y = AccessibilityTree::new();
    assert!(a11y.sync(&app.semantics(), "Collections", [10, 20], [800, 480]));
    let snap = a11y.format_snapshot();
    assert!(snap.contains("TabList"), "{snap}");
    assert!(
        snap.contains("Tab label=\"Overview\" selected=true"),
        "{snap}"
    );
    assert!(
        snap.contains("Tab label=\"Details\" selected=false"),
        "{snap}"
    );
    assert!(snap.contains("ListBox label=\"Services\""), "{snap}");
    assert!(
        snap.contains("ListBoxOption label=\"api\" selected=true"),
        "{snap}"
    );
    assert!(
        snap.contains("ListBoxOption label=\"worker\" selected=false"),
        "{snap}"
    );
    assert!(snap.contains("Table"), "{snap}");
    assert!(snap.contains("ColumnHeader label=\"Host\""), "{snap}");
    assert!(snap.contains("ColumnHeader label=\"Status\""), "{snap}");
    assert!(snap.contains("Cell label=\"node-1\""), "{snap}");

    let details_tab = app
        .semantics()
        .nodes()
        .find(|n| n.role == SemanticRole::Tab && n.name.as_deref() == Some("Details"))
        .expect("details tab")
        .id;
    app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
        details_tab,
        HostSemanticActionKind::Activate,
    )));
    pump(&mut app);

    assert!(a11y.sync(&app.semantics(), "Collections", [10, 20], [800, 480]));
    let after = a11y.format_snapshot();
    assert!(
        after.contains("Tab label=\"Details\" selected=true"),
        "{after}"
    );
    assert!(
        a11y.last_changed_node_count() <= 4,
        "update must be incremental"
    );
}

#[test]
fn terminal_pane_exposes_text_cursor_and_selection_incrementally() {
    let screen = Rc::new(RefCell::new(tui_lipan::TerminalScreen::new(6, 40, 100)));
    screen
        .borrow_mut()
        .process_bytes(b"\x1b]0;bash\x07cargo test\r\nok 42 passed\r\n$ ");

    let mut app = new_hosted(TerminalGallery { screen });
    let mut a11y = AccessibilityTree::new();
    assert!(a11y.sync(&app.semantics(), "Terminal", [10, 20], [800, 480]));
    let snap = a11y.format_snapshot();
    assert!(snap.contains("Terminal label=\"bash\""), "{snap}");
    assert!(snap.contains("TextRun value=\"cargo test\\n\""), "{snap}");
    assert!(snap.contains("TextRun value=\"ok 42 passed\\n\""), "{snap}");
    assert!(snap.contains("TextRun value=\"$ \\n\""), "{snap}");
    assert!(
        snap.contains("sel=(2:2..2:2)"),
        "caret at prompt end: {snap}"
    );

    let term_id = app
        .semantics()
        .nodes()
        .find(|n| n.role == SemanticRole::Terminal)
        .expect("terminal")
        .id;
    app.dispatch(HostEvent::SemanticAction(HostSemanticAction::new(
        term_id,
        HostSemanticActionKind::SetTextSelection {
            anchor: 0,
            focus: 5,
        },
    )));
    pump(&mut app);

    assert!(a11y.sync(&app.semantics(), "Terminal", [10, 20], [800, 480]));
    let after = a11y.format_snapshot();
    assert!(
        after.contains("sel=(0:0..0:5)"),
        "selection reflected: {after}"
    );
}

struct WorkspaceShellGallery;

impl Component for WorkspaceShellGallery {
    type Message = ();
    type Properties = ();
    type State = ();

    fn create_state(&self, (): &()) {}

    fn update(&mut self, (): (), _ctx: &mut Context<Self>) -> Update {
        Update::none()
    }

    fn view(&self, _ctx: &Context<Self>) -> Element {
        let tabs = DraggableTabBar::new()
            .tabs([DraggableTab::new("dev"), DraggableTab::new("ops")])
            .selected(0)
            .position_label(|slot, base| format!("{}:{base}", slot + 1).into());

        let tree = Tree::forest([
            TreeNode::new("src")
                .expanded(true)
                .child(TreeNode::new("main.rs")),
            TreeNode::new("docs")
                .expanded(false)
                .child(TreeNode::new("readme.md")),
        ])
        .height(Length::Px(5));

        let doc = DocumentView::new("Release notes\nLine two")
            .wrap(true)
            .line_numbers(false)
            .border(false)
            .width(Length::Px(30))
            .height(Length::Px(4));

        let menu = ContextMenu::new(Text::new("Anchor"))
            .open(true)
            .anchor(Some((40, 2)))
            .entries([
                ContextMenuEntry::action("copy", "Copy").detail("Ctrl+C"),
                ContextMenuEntry::submenu(
                    "move",
                    "Move to",
                    [ContextMenuEntry::action("w2", "Workspace 2")],
                ),
            ]);

        Canvas::new()
            .child_at(
                Rect {
                    x: 0,
                    y: 0,
                    w: 80,
                    h: 1,
                },
                tabs,
            )
            .child_at(
                Rect {
                    x: 0,
                    y: 2,
                    w: 30,
                    h: 6,
                },
                tree,
            )
            .child_at(
                Rect {
                    x: 0,
                    y: 9,
                    w: 35,
                    h: 5,
                },
                doc,
            )
            .child_at(
                Rect {
                    x: 40,
                    y: 2,
                    w: 20,
                    h: 1,
                },
                menu,
            )
            .into()
    }
}

#[test]
fn workspace_shell_exposes_canvas_group_position_tabs_document_menu_and_tree_items() {
    let app = new_hosted(WorkspaceShellGallery);
    let mut a11y = AccessibilityTree::new();
    assert!(a11y.sync(&app.semantics(), "Workspace", [10, 20], [800, 480]));
    let snap = a11y.format_snapshot();

    // Canvas is Group, not Image.
    assert!(snap.contains("Group"), "canvas group: {snap}");
    assert!(!snap.contains("Image"), "canvas must not be Image: {snap}");
    // DraggableTabBar position_label names.
    assert!(snap.contains("Tab label=\"1:dev\""), "tab 1: {snap}");
    assert!(snap.contains("Tab label=\"2:ops\""), "tab 2: {snap}");
    // DocumentView projects as Document with read-only TextRun children.
    assert!(
        snap.contains("Document [readonly]"),
        "document role: {snap}"
    );
    assert!(
        snap.contains("TextRun value=\"Release notes\\n\""),
        "document text run: {snap}"
    );
    // ContextMenu projects as Menu with MenuItem children and shortcut description / submenu state.
    assert!(snap.contains("Menu [focused]"), "menu container: {snap}");
    assert!(
        snap.contains("MenuItem label=\"Copy\" desc=\"Ctrl+C\""),
        "menu item: {snap}"
    );
    assert!(
        snap.contains("MenuItem label=\"Move to\"") && snap.contains("expanded=false"),
        "submenu item: {snap}"
    );
    // Tree rows project as TreeItem with expanded state and 1-based level.
    assert!(
        snap.contains("TreeItem label=\"src\"")
            && snap.contains("expanded=true level=1")
            && snap.contains("TreeItem label=\"main.rs\"")
            && snap.contains("level=2")
            && snap.contains("TreeItem label=\"docs\"")
            && snap.contains("expanded=false level=1"),
        "tree items with expanded and level: {snap}"
    );

    // Unchanged frame emits nothing.
    assert!(!a11y.sync(&app.semantics(), "Workspace", [10, 20], [800, 480]));
    assert_eq!(a11y.last_changed_node_count(), 0);
}
