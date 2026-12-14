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
}

#[derive(Clone, Copy, Default)]
struct Edges {
    padding: [i32; 4],
    margin: [i32; 4],
}

impl Edges {
    fn add(&mut self, s: Style) {
        for (i, n) in [s.vertical, s.pad_right, s.pad_bottom, s.horizontal]
            .into_iter()
            .enumerate()
        {
            self.padding[i] += n;
        }
        for (i, n) in [s.before, s.right, s.after, s.left].into_iter().enumerate() {
            self.margin[i] += n;
        }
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
    siblings: bool,
}

impl Frame {
    fn new(s: Style, edges: Edges) -> Self {
        Self {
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
        nodes.push(Self::Box(Box::new(Element {
            kind,
            style,
            children,
            contains_table,
        })));
    }
}

impl Element {
    fn layout(&self, blocks: &mut [Block], mut ctx: Context) {
        let mut s = self.style;
        if !s.authored_padding {
            // Default paragraph spacing yields to an enclosing authored inset.
            if ctx.edges.padding[0] != 0 {
                s.vertical = 0;
            }
            if ctx.edges.padding[2] != 0 {
                s.pad_bottom = 0;
            }
        }
        ctx.edges.add(s);
        let child_button = self
            .children
            .iter()
            .any(|n| matches!(n,Node::Box(b) if b.kind==Kind::Inline));
        let is_cell = self.kind == Kind::Cell;
        let owns_table = is_cell && self.contains_table;
        let needs_surface = s.backdrop != 0 || s.cell_height != 0 || s.radius != 0 || s.border != 0;
        if owns_table && (ctx.siblings || needs_surface || self.children.len() > 1) {
            let f = Frame::new(s, ctx.edges);
            if ctx.siblings || ctx.band.is_some() {
                ctx.column = Some(f);
            } else {
                ctx.band = Some(f);
            }
            ctx.edges = Edges::default();
            ctx.cell = None;
        } else if is_cell
            && !owns_table
            && (self.children.len() > 1
                || (child_button
                    && (needs_surface || ctx.edges.padding != [0; 4] || s.bg.is_some())))
        {
            // Keep a column's geometry independent of its first run. An
            // unresolved image may disappear without taking this box away.
            ctx.cell = Some(Frame::new(s, ctx.edges));
            ctx.edges.padding = [0; 4];
        } else if self.kind == Kind::Block
            && self.children.len() > 1
            && s.cell != 0
            && s.backdrop != 0
            && s.backdrop != s.cell_backdrop
        {
            let mut f = Frame::new(s, ctx.edges);
            if let Some(parent) = ctx.cell {
                for (p, extra) in f.padding.iter_mut().zip(parent.padding) {
                    *p += extra;
                }
            }
            ctx.cell = Some(f);
            ctx.edges.padding = [0; 4];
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
        if let Some(c) = self.cell {
            s.owns_column = true;
            [
                s.cell_pad_y,
                s.cell_pad_right,
                s.cell_pad_bottom,
                s.cell_pad_x,
            ] = c.padding;
            s.cell_bg = c.paper;
            s.cell_radius = c.radius;
            s.cell_width = c.fixed;
            s.cell_height = c.height;
            s.cell_border = c.border;
            s.cell_stroke = c.stroke;
            s.cell_backdrop = c.backdrop;
            s.cell_repeat = c.repeat;
        }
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
        for f in [self.band, self.column].into_iter().flatten() {
            if s.backdrop == f.backdrop {
                s.backdrop = 0;
            }
            if s.cell_backdrop == f.backdrop {
                s.cell_backdrop = 0;
            }
            if s.bg == f.paper {
                s.cell_bg = None;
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
