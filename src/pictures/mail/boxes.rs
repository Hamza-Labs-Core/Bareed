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
    inside: [bool; 4],
    pending: [i32; 4],
}

impl Edges {
    fn add(&mut self, s: Style, cell: bool) {
        let padding = [s.vertical, s.pad_right, s.pad_bottom, s.horizontal];
        for (i, n) in [s.before, s.right, s.after, s.left].into_iter().enumerate() {
            if i % 2 == 1 {
                self.margin[i] += n;
            } else {
                // Collapse adjoining edges first, then consume the chain at
                // its own boundary. Earlier padding cannot split this chain.
                self.pending[i] = self.pending[i].max(n);
                if cell || s.border > 0 || s.own_bg || padding[i] != 0 {
                    self.finish(i);
                    self.inside[i] = cell || s.border > 0 || s.bg.is_some();
                }
            }
            self.padding[i] += padding[i];
        }
    }
    fn finish(&mut self, i: usize) {
        let n = std::mem::take(&mut self.pending[i]);
        if self.inside[i] {
            self.padding[i] += n;
        } else {
            self.margin[i] += n;
        }
    }
    fn resolved(mut self) -> Self {
        self.finish(0);
        self.finish(2);
        self
    }
    fn clear(&mut self, side: usize) {
        self.padding[side] = 0;
        self.margin[side] = 0;
        self.pending[side] = 0;
    }
    fn apply(self, s: &mut Style) {
        [s.vertical, s.pad_right, s.pad_bottom, s.horizontal] = self.padding;
        [s.before, s.right, s.after, s.left] = self.margin;
    }
}

#[derive(Default, Clone)]
struct Context {
    edges: Edges,
    frames: Vec<Frame>,
    siblings: bool,
    column: Option<usize>,
    hybrid: Option<(usize, i32)>,
}

impl Frame {
    fn new(s: Style, edges: Edges) -> Self {
        Self {
            band: false,
            first: false,
            last: false,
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
        let cell = self.kind == Kind::Cell;
        ctx.edges.add(s, cell);
        let padded = ctx.edges.padding != [0; 4];
        let painted = s.bg.is_some();
        let decorated = s.backdrop != 0 || s.cell_height != 0 || s.radius != 0 || s.border != 0;
        let badges = cell
            && self.children.len() > 1
            && self.children.iter().all(|node| match node {
                Node::Box(b) if b.kind == Kind::Inline => {
                    matches!(b.children.as_slice(),[Node::Run(i)] if !blocks[*i].src.is_empty())
                }
                Node::Run(i) => blocks[*i].style.inline_box && !blocks[*i].src.is_empty(),
                _ => false,
            });
        let hybrid=cell && self.children.len()>1 && self.children.iter().all(|n| matches!(n,Node::Box(b) if b.kind==Kind::Block && b.style.inline_box && b.style.max_width>0));
        let wrapper = cell
            && (decorated || painted && padded)
            && matches!(self.children.as_slice(),[Node::Box(b)] if b.kind==Kind::Block && b.style.own_bg && !b.contains_button);
        let table_surface = cell
            && self.contains_table
            && (ctx.siblings || decorated || self.children.len() > 1 || padded);
        let button_parent = matches!(self.kind, Kind::Block | Kind::Cell)
            && self.contains_button
            && !self.contains_table
            && (padded || decorated || s.own_bg);
        let group = cell
            && !badges
            && !hybrid
            && !self.contains_table
            && (self.children.len() > 1
                || (decorated
                    && matches!(&self.children[0],Node::Box(b) if b.style.backdrop!=s.backdrop && b.style.backdrop!=0)));
        let child_art = self.kind == Kind::Block
            && s.cell != 0
            && s.backdrop != 0
            && s.backdrop != s.parent_backdrop;
        let band =
            table_surface || wrapper || (badges || hybrid) && (padded || painted || decorated);
        // Bands retain their own internal rows. Only actual sibling cells
        // establish a column, whose descendants keep that row identity.
        if band || !badges && (button_parent || group || child_art) {
            let mut f = Frame::new(s, ctx.edges.resolved());
            let mut parents = ctx.frames.iter().rev();
            if parents.clone().find_map(|p| p.paper) == f.paper && !s.own_bg {
                f.paper = None;
            }
            if parents
                .find(|p| p.backdrop != 0)
                .is_some_and(|p| p.backdrop == f.backdrop)
            {
                f.backdrop = 0;
            }
            if ctx.column.is_none() && ctx.siblings && cell && table_surface {
                ctx.column = Some(ctx.frames.len());
            }
            f.band =
                band && ctx.column.is_none() && !ctx.siblings && ctx.frames.iter().all(|p| p.band);
            ctx.frames.push(f);
            ctx.edges = Edges::default();
        }
        let horizontal = self.kind == Kind::Row || hybrid || badges;
        for (i, child) in self.children.iter().enumerate() {
            let mut next = ctx.clone();
            next.siblings = horizontal && self.children.len() > 1;
            if hybrid {
                next.hybrid = Some((s.owner + i + 1, 100 / self.children.len() as i32));
            }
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
                Node::Run(index) => next.emit(&mut blocks[*index], s.owner),
                Node::Box(b) => b.layout(blocks, next),
            }
        }
    }
}

impl Context {
    fn emit(mut self, block: &mut Block, owner: usize) {
        let s = &mut block.style;
        if s.owner != owner {
            self.edges.add(*s, false);
        }
        self.edges.resolved().apply(s);
        let bands = self.frames.partition_point(|f| f.band);
        s.frame = self.frames.first().copied().filter(|f| f.band);
        s.underlay = self.frames.iter().rev().find_map(|f| f.paper);
        if s.own_bg && self.frames.last().is_none_or(|f| f.owner != s.owner) {
            s.underlay = None;
        }
        if self
            .frames
            .iter()
            .rev()
            .find(|f| f.backdrop != 0)
            .is_some_and(|f| f.backdrop == s.backdrop)
        {
            s.backdrop = 0;
        }
        if let Some(f) = self.frames.get(bands).copied() {
            if self.column.is_some() {
                s.column_frame = Some(f);
            } else {
                s.surface = Some(f);
            }
        }
        // Project only the row and column heads into Style. Intermediate
        // surfaces remain ordered, with no nesting limit beyond the parser.
        block.layers = self
            .frames
            .into_iter()
            .enumerate()
            .filter_map(|(i, f)| (i != bands && !(f.band && i == 0)).then_some(f))
            .collect();
        if let Some(c) = s.column_frame {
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
        if let Some((id, pct)) = self.hybrid {
            s.cell = id;
            s.percent = pct;
            s.table_fill = true;
        }
        if s.table_paper == s.underlay {
            s.table_paper = None;
        }
        if s.frame.is_some_and(|f| f.cell == s.cell) {
            s.cell_border = 0;
            if !block.src.is_empty() && s.radius == s.cell_radius {
                s.radius = 0;
            }
        }
        // A link in a shrink-to-fit table gets its decoration from the td.
        if !block.link.is_empty()
            && !s.button
            && !s.table_fill
            && s.cell_radius > 0
            && (s.horizontal > 0 || s.vertical > 0)
            && block.src.is_empty()
        {
            s.button = true;
            s.button_align = s.table_placement;
            s.radius = s.cell_radius;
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
