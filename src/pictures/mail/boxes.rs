//! Layout tree for the bounded mail dialect. Each styled element owns its
//! edges. Leaves index the worker's runs so no image buffers or text need
//! copying. Slint models are built only after pictures have been filtered.
use super::{Block, Frame, Style};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Block,
    Table,
    Row,
    Cell,
    Inline,
}

pub(super) enum Node {
    Run(usize),
    Box(Box<Element>),
}

pub(super) struct Element {
    kind: Kind,
    style: Style,
    children: Vec<Node>,
    contains_table: bool,
    contains_button: bool,
}

#[derive(Clone, Copy, Default)]
struct Edges {
    padding: [i32; 4],
    margin: [i32; 4],
    separated: bool,
}

impl Edges {
    fn add(&mut self, s: Style) {
        for (i, n) in [s.before, s.right, s.after, s.left].into_iter().enumerate() {
            if i % 2 == 0 && self.padding[i] == 0 && !self.separated {
                self.margin[i] = self.margin[i].max(n);
            } else {
                self.margin[i] += n;
            }
        }
        for (i, n) in [s.vertical, s.pad_right, s.pad_bottom, s.horizontal]
            .into_iter()
            .enumerate()
        {
            self.padding[i] += n;
        }
        self.separated |= s.border > 0;
    }
    fn clear(&mut self, side: usize) {
        self.padding[side] = 0;
        self.margin[side] = 0;
    }
    fn apply(self, s: &mut Style) {
        [s.vertical, s.pad_right, s.pad_bottom, s.horizontal] = self.padding;
        [s.before, s.right, s.after, s.left] = self.margin;
    }
}

#[derive(Default, Clone, Copy)]
struct Context {
    edges: Edges,
    column: Option<Frame>,
    band: Option<Frame>,
    cell: Option<Frame>,
    inner: Option<Frame>,
    siblings: bool,
}

impl Frame {
    fn new(s: Style, edges: Edges) -> Self {
        Self {
            owner: s.owner,
            margin: edges.margin,
            cell: s.cell,
            row: s.row,
            table: s.table,
            fill: s.table_fill,
            rtl: s.row_rtl,
            percent: s.percent,
            fixed: s.cell_width,
            spacing: s.spacing,
            table_paper: s.table_paper,
            height: s.cell_height,
            backdrop: s.backdrop,
            repeat: s.repeat,
            paper: s.bg,
            placement: s.table_placement,
            column: s.table_column,
            padding: edges.padding,
            valign: s.valign,
            radius: s.radius,
            border: s.border,
            stroke: s.stroke,
        }
    }
}

impl Node {
    pub(super) fn close(nodes: &mut Vec<Node>, start: usize, name: &str, style: Style) {
        if nodes.len() == start {
            return;
        }
        let kind = match name {
            "table" => Kind::Table,
            "tr" => Kind::Row,
            "td" | "th" => Kind::Cell,
            _ if style.button => Kind::Inline,
            _ => Kind::Block,
        };
        let children = nodes.split_off(start);
        let contains_table = kind == Kind::Table
            || children
                .iter()
                .any(|n| matches!(n,Node::Box(b) if b.contains_table));
        let contains_button = kind == Kind::Inline
            || (kind != Kind::Table
                && children
                    .iter()
                    .any(|n| matches!(n, Node::Box(b) if b.contains_button)));
        nodes.push(Self::Box(Box::new(Element {
            kind,
            style,
            children,
            contains_table,
            contains_button,
        })));
    }
}

impl Element {
    fn layout(&self, blocks: &mut [Block], mut ctx: Context) {
        let mut s = self.style;
        if !s.authored_padding {
            // Paragraph defaults yield to the containing inset. They are
            // not part of the padding of a button inside the paragraph.
            if ctx.edges.padding[0] != 0 || self.contains_button {
                s.vertical = 0;
            }
            if ctx.edges.padding[2] != 0 || self.contains_button {
                s.pad_bottom = 0;
            }
        }
        ctx.edges.add(s);
        let padded = ctx.edges.padding != [0; 4];
        let painted = s.bg.is_some() && s.bg != s.outer;
        let decorated = s.backdrop != 0 || s.cell_height != 0 || s.radius != 0 || s.border != 0;
        let cell = self.kind == Kind::Cell;
        let wrapper = cell
            && padded
            && painted
            && self.children.len() == 1
            && matches!(&self.children[0], Node::Box(b) if b.kind==Kind::Block && b.style.bg!=s.bg && !b.contains_button);
        let table_surface = cell
            && self.contains_table
            && (ctx.siblings || decorated || self.children.len() > 1 || (painted && padded));
        let button_parent = matches!(self.kind, Kind::Block | Kind::Cell)
            && self.contains_button
            && self.children.len() == 1
            && !self.contains_table
            && (padded || decorated || painted);
        let child_art = self.kind == Kind::Block
            && s.cell != 0
            && s.backdrop != 0
            && s.backdrop != s.cell_backdrop;
        // Adjacent image links form an inline row. A transparent wrapper
        // must not create a separate vertical stack around each badge.
        let badges = cell
            && !padded
            && !decorated
            && !painted
            && self.children.iter().all(|node| match node {
                Node::Box(b) if b.kind == Kind::Inline => {
                    matches!(b.children.as_slice(),[Node::Run(i)] if !blocks[*i].src.is_empty())
                }
                _ => false,
            });
        let group = cell
            && !badges
            && !self.contains_table
            && (self.children.len() > 1
                || (decorated
                    && matches!(&self.children[0], Node::Box(b) if b.style.backdrop!=s.backdrop && b.style.backdrop!=0)));
        if table_surface || wrapper || button_parent || group || child_art {
            let mut f = Frame::new(s, ctx.edges);
            // A column owns the row identity and width. A descendant can
            // introduce another paint surface but cannot change either.
            if let Some(parent) = ctx.inner.or(ctx.cell).or(ctx.column).or(ctx.band) {
                if f.backdrop == parent.backdrop {
                    f.backdrop = 0;
                }
                if f.paper == parent.paper {
                    f.paper = None;
                }
            }
            if ctx.column.is_some() || ctx.cell.is_some() {
                if ctx.inner.is_none() {
                    ctx.inner = Some(f);
                    ctx.edges = Edges::default();
                }
            } else if table_surface || wrapper {
                if ctx.siblings || ctx.band.is_some() {
                    ctx.column = Some(f);
                } else {
                    ctx.band = Some(f);
                }
                ctx.edges = Edges::default();
            } else {
                ctx.cell = Some(f);
                ctx.edges = Edges::default();
            }
        }
        let horizontal = self.kind == Kind::Row;
        for (i, child) in self.children.iter().enumerate() {
            let mut next = ctx;
            next.siblings = horizontal && self.children.len() > 1;
            let (start, end) = if !horizontal {
                (0, 2)
            } else if s.row_rtl {
                (1, 3)
            } else {
                (3, 1)
            };
            if i > 0 {
                next.edges.clear(start);
            }
            if i + 1 < self.children.len() {
                next.edges.clear(end);
            }
            match child {
                Node::Run(index) => next.emit(&mut blocks[*index].style, s.owner),
                Node::Box(b) => b.layout(blocks, next),
            }
        }
    }
}

impl Context {
    fn emit(mut self, s: &mut Style, owner: usize) {
        if s.owner != owner {
            self.edges.add(*s);
        }
        self.edges.apply(s);
        s.surface = self.cell;
        s.inner_frame = self.inner;
        s.frame = self.band;
        s.column_frame = self.column;
        if let Some(c) = self.column {
            s.row = c.row;
            s.cell = c.cell;
            s.table = c.table;
            s.table_fill = c.fill;
            s.table_column = c.column;
            s.table_placement = c.placement;
            s.table_paper = c.table_paper;
            s.placement = c.placement;
            s.column = c.column;
            s.row_rtl = c.rtl;
            s.spacing = c.spacing;
            s.percent = c.percent;
        }
        if let Some(f) = self.inner.or(self.cell).or(self.column).or(self.band) {
            if s.bg == f.paper {
                s.table_paper = None;
            }
        }
    }
}

pub(super) fn layout(tree: &[Node], blocks: &mut [Block]) {
    for node in tree {
        if let Node::Box(b) = node {
            b.layout(blocks, Context::default());
        }
    }
}
