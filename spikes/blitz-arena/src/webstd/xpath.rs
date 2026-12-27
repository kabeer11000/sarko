//! XPath 1.0 (https://www.w3.org/TR/1999/REC-xpath-19991116/) over the Blitz tree, behind
//! `document.evaluate` (webstd/xpath.js, DOM "XPath"). Op 1240 evaluate(context node id,
//! context attribute name or "", expression) -> "n<number>", "s<string>", "b0|1", or "N" and one
//! "id" or "id\x01attribute" per line in document order. A bad expression throws.
//!
//! An unprefixed name test matches HTML elements ASCII case-insensitively, as in browsers.
//! ponytail: prefixes are the conventional ones (svg, math, xhtml, xlink, xml), the JS
//! resolver is not called; shadow trees are skipped, but light children that were distributed
//! into one are not walked from their host.

use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::node::NodeData;
use blitz_dom::{BaseDocument, NodeId};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct XNode {
    id: NodeId,
    attr: Option<usize>,
}

enum Value {
    Nodes(Vec<XNode>),
    Num(f64),
    Str(String),
    Bool(bool),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    Own,
}

#[derive(Debug)]
enum Test {
    Node,
    Text,
    Comment,
    Pi,
    /// (namespace prefix, local name or "*")
    Name(Option<String>, String),
}

#[derive(Debug)]
struct Step {
    axis: Axis,
    test: Test,
    preds: Vec<Expr>,
}

#[derive(Debug)]
enum Expr {
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Compare(&'static str, Box<Expr>, Box<Expr>),
    Arith(&'static str, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Union(Box<Expr>, Box<Expr>),
    Literal(String),
    Number(f64),
    Call(String, Vec<Expr>),
    /// A primary expression with predicates.
    Filter(Box<Expr>, Vec<Expr>),
    /// Steps from the context node, from the root, or from the nodes of an expression.
    Path(Option<Box<Expr>>, bool, Vec<Step>),
}

#[derive(Debug, PartialEq, Clone)]
enum Tok {
    Op(&'static str),
    Name(String),
    Num(f64),
    Lit(String),
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    const OPS: [&str; 22] = ["//", "::", "..", "!=", "<=", ">=", "/", "(", ")", "[", "]", ".", "@", ",", "|", "+", "-", "=", "<", ">", "*", "$"];
    let b = s.as_bytes();
    let (mut i, mut out) = (0, Vec::new());
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'"' || c == b'\'' {
            let end = s[i + 1..].find(c as char).ok_or("unterminated string")?;
            out.push(Tok::Lit(s[i + 1..i + 1 + end].to_string()));
            i += end + 2;
        } else if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            out.push(Tok::Num(s[start..i].parse().map_err(|_| "bad number")?));
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = i;
            let part = |i: usize| b.get(i).is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.' || c >= 0x80);
            while part(i) {
                i += 1;
            }
            // prefix:name and prefix:* are one token; "::" is the axis separator.
            if b.get(i) == Some(&b':') && b.get(i + 1) != Some(&b':') {
                i += 1;
                if b.get(i) == Some(&b'*') {
                    i += 1;
                } else {
                    while part(i) {
                        i += 1;
                    }
                }
            }
            out.push(Tok::Name(s[start..i].to_string()));
        } else {
            let op = OPS.iter().find(|o| s[i..].starts_with(**o)).ok_or_else(|| format!("unexpected character at {i}"))?;
            out.push(Tok::Op(op));
            i += op.len();
        }
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    i: usize,
    depth: u32,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }

    fn eat(&mut self, op: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Op(o)) if *o == op);
        self.i += hit as usize;
        hit
    }

    fn expect(&mut self, op: &str) -> Result<(), String> {
        if self.eat(op) { Ok(()) } else { Err(format!("expected {op}")) }
    }

    /// An operator name (and, or, div, mod): only where an operator can stand.
    fn eat_word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Name(n)) if n == w);
        self.i += hit as usize;
        hit
    }

    fn expr(&mut self) -> Result<Expr, String> {
        // Recursion is bounded: a page's expression must not overflow the stack.
        self.depth += 1;
        if self.depth > 100 {
            return Err("expression too deep".into());
        }
        let mut l = self.and()?;
        while self.eat_word("or") {
            l = Expr::Or(l.into(), self.and()?.into());
        }
        self.depth -= 1;
        Ok(l)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut l = self.binary(0)?;
        while self.eat_word("and") {
            l = Expr::And(l.into(), self.binary(0)?.into());
        }
        Ok(l)
    }

    /// Left-associative levels: equality, relational, additive, multiplicative.
    fn binary(&mut self, level: usize) -> Result<Expr, String> {
        const LEVELS: [&[&str]; 4] = [&["=", "!="], &["<=", ">=", "<", ">"], &["+", "-"], &["*", "div", "mod"]];
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut l = self.binary(level + 1)?;
        loop {
            let Some(&op) = LEVELS[level].iter().find(|&&op| self.eat(op) || self.eat_word(op)) else { return Ok(l) };
            let r = self.binary(level + 1)?;
            l = if level < 2 { Expr::Compare(op, l.into(), r.into()) } else { Expr::Arith(op, l.into(), r.into()) };
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        let mut negations = 0;
        while self.eat("-") {
            negations += 1;
        }
        let mut e = self.path()?;
        while self.eat("|") {
            e = Expr::Union(e.into(), self.path()?.into());
        }
        // An odd count negates; an even count still converts to a number.
        if negations > 0 {
            e = Expr::Neg(e.into());
            if negations % 2 == 0 {
                e = Expr::Neg(e.into());
            }
        }
        Ok(e)
    }

    fn path(&mut self) -> Result<Expr, String> {
        let is_node_type = |n: &str| matches!(n, "node" | "text" | "comment" | "processing-instruction");
        let primary = match self.peek() {
            Some(Tok::Lit(_) | Tok::Num(_) | Tok::Op("(" | "$")) => true,
            Some(Tok::Name(n)) => !is_node_type(n) && matches!(self.t.get(self.i + 1), Some(Tok::Op("("))),
            _ => false,
        };
        if primary {
            let t = self.t[self.i].clone();
            self.i += 1;
            let mut e = match t {
                Tok::Lit(s) => Expr::Literal(s),
                Tok::Num(n) => Expr::Number(n),
                Tok::Op("(") => {
                    let e = self.expr()?;
                    self.expect(")")?;
                    e
                }
                Tok::Name(name) => {
                    self.expect("(")?;
                    let mut args = Vec::new();
                    while !self.eat(")") {
                        if !args.is_empty() {
                            self.expect(",")?;
                        }
                        args.push(self.expr()?);
                    }
                    arity(&name, args.len())?;
                    Expr::Call(name, args)
                }
                _ => return Err("variables are not supported".into()),
            };
            let preds = self.predicates()?;
            if !preds.is_empty() {
                e = Expr::Filter(e.into(), preds);
            }
            let mut steps = Vec::new();
            if self.eat("//") {
                steps.push(any_descendant());
                self.steps(&mut steps)?;
            } else if self.eat("/") {
                self.steps(&mut steps)?;
            }
            return Ok(if steps.is_empty() { e } else { Expr::Path(Some(e.into()), false, steps) });
        }
        let mut steps = Vec::new();
        if self.eat("//") {
            steps.push(any_descendant());
            self.steps(&mut steps)?;
            return Ok(Expr::Path(None, true, steps));
        }
        if self.eat("/") {
            if matches!(self.peek(), Some(Tok::Name(_) | Tok::Op("." | ".." | "@" | "*"))) {
                self.steps(&mut steps)?;
            }
            return Ok(Expr::Path(None, true, steps));
        }
        self.steps(&mut steps)?;
        Ok(Expr::Path(None, false, steps))
    }

    fn steps(&mut self, out: &mut Vec<Step>) -> Result<(), String> {
        loop {
            out.push(self.step()?);
            if self.eat("//") {
                out.push(any_descendant());
            } else if !self.eat("/") {
                return Ok(());
            }
        }
    }

    fn step(&mut self) -> Result<Step, String> {
        if self.eat(".") {
            return Ok(Step { axis: Axis::Own, test: Test::Node, preds: self.predicates()? });
        }
        if self.eat("..") {
            return Ok(Step { axis: Axis::Parent, test: Test::Node, preds: self.predicates()? });
        }
        let mut axis = Axis::Child;
        if self.eat("@") {
            axis = Axis::Attribute;
        } else if let (Some(Tok::Name(n)), Some(Tok::Op("::"))) = (self.peek(), self.t.get(self.i + 1)) {
            axis = match n.as_str() {
                "ancestor" => Axis::Ancestor,
                "ancestor-or-self" => Axis::AncestorOrSelf,
                "attribute" => Axis::Attribute,
                "child" => Axis::Child,
                "descendant" => Axis::Descendant,
                "descendant-or-self" => Axis::DescendantOrSelf,
                "following" => Axis::Following,
                "following-sibling" => Axis::FollowingSibling,
                "namespace" => Axis::Namespace,
                "parent" => Axis::Parent,
                "preceding" => Axis::Preceding,
                "preceding-sibling" => Axis::PrecedingSibling,
                "self" => Axis::Own,
                _ => return Err(format!("unknown axis {n}")),
            };
            self.i += 2;
        }
        let test = match self.peek().cloned() {
            Some(Tok::Op("*")) => {
                self.i += 1;
                Test::Name(None, "*".into())
            }
            Some(Tok::Name(n)) => {
                self.i += 1;
                if self.eat("(") {
                    let test = match n.as_str() {
                        "node" => Test::Node,
                        "text" => Test::Text,
                        "comment" => Test::Comment,
                        "processing-instruction" => {
                            if matches!(self.peek(), Some(Tok::Lit(_))) {
                                self.i += 1;
                            }
                            Test::Pi
                        }
                        _ => return Err(format!("unknown node type {n}")),
                    };
                    self.expect(")")?;
                    test
                } else {
                    match n.split_once(':') {
                        Some((p, l)) if matches!(p, "svg" | "math" | "xhtml" | "html" | "xlink" | "xml") => Test::Name(Some(p.into()), l.into()),
                        Some((p, _)) => return Err(format!("unknown namespace prefix {p}")),
                        None => Test::Name(None, n),
                    }
                }
            }
            _ => return Err("expected a step".into()),
        };
        Ok(Step { axis, test, preds: self.predicates()? })
    }

    fn predicates(&mut self) -> Result<Vec<Expr>, String> {
        let mut out = Vec::new();
        while self.eat("[") {
            out.push(self.expr()?);
            self.expect("]")?;
        }
        Ok(out)
    }
}

fn any_descendant() -> Step {
    Step { axis: Axis::DescendantOrSelf, test: Test::Node, preds: Vec::new() }
}

fn arity(name: &str, n: usize) -> Result<(), String> {
    let (min, max) = match name {
        "last" | "position" | "true" | "false" => (0, 0),
        "count" | "id" | "not" | "boolean" | "floor" | "ceiling" | "round" | "sum" | "lang" => (1, 1),
        "local-name" | "namespace-uri" | "name" | "string" | "string-length" | "normalize-space" | "number" => (0, 1),
        "starts-with" | "contains" | "substring-before" | "substring-after" => (2, 2),
        "substring" => (2, 3),
        "translate" => (3, 3),
        "concat" => (2, usize::MAX),
        _ => return Err(format!("unknown function {name}()")),
    };
    if n < min || n > max { Err(format!("wrong number of arguments for {name}()")) } else { Ok(()) }
}

fn parse(src: &str) -> Result<Expr, String> {
    let mut p = Parser { t: lex(src)?, i: 0, depth: 0 };
    let e = p.expr()?;
    if p.i < p.t.len() {
        return Err("unexpected text after the expression".into());
    }
    Ok(e)
}

struct Eval<'a> {
    doc: &'a BaseDocument,
}

impl Eval<'_> {
    fn parent(&self, n: XNode) -> Option<XNode> {
        let id = if n.attr.is_some() { Some(n.id) } else { self.doc.get_node(n.id)?.parent };
        id.map(|id| XNode { id, attr: None })
    }

    /// Children as the page sees them (no shadow trees).
    fn children(&self, n: XNode) -> Vec<XNode> {
        let Some(node) = n.attr.is_none().then(|| self.doc.get_node(n.id)).flatten() else { return Vec::new() };
        node.children
            .iter()
            .filter(|&&c| self.doc.get_node(c).is_some_and(|c| !c.element_data().is_some_and(|e| &*e.name.local == "sarko-shadow-root")))
            .map(|&id| XNode { id, attr: None })
            .collect()
    }

    fn descendants(&self, n: XNode, out: &mut Vec<XNode>) {
        let mut stack = self.children(n);
        stack.reverse();
        while let Some(c) = stack.pop() {
            out.push(c);
            stack.extend(self.children(c).into_iter().rev());
        }
    }

    fn attributes(&self, n: XNode) -> Vec<XNode> {
        let len = match n.attr {
            None => self.doc.get_node(n.id).and_then(|x| x.element_data()).map_or(0, |e| e.attrs().len()),
            Some(_) => 0,
        };
        (0..len).map(|i| XNode { id: n.id, attr: Some(i) }).collect()
    }

    /// The axis from `n`, in the axis's own order (reverse axes: nearest first).
    fn axis(&self, n: XNode, axis: Axis) -> Vec<XNode> {
        let mut out = Vec::new();
        let ancestors = |mut a: XNode, out: &mut Vec<XNode>| {
            while let Some(p) = self.parent(a) {
                out.push(p);
                a = p;
            }
        };
        match axis {
            Axis::Own => out.push(n),
            Axis::Child => out = self.children(n),
            Axis::Attribute => out = self.attributes(n),
            Axis::Parent => out.extend(self.parent(n)),
            Axis::Ancestor => ancestors(n, &mut out),
            Axis::AncestorOrSelf => {
                out.push(n);
                ancestors(n, &mut out);
            }
            Axis::Descendant => self.descendants(n, &mut out),
            Axis::DescendantOrSelf => {
                out.push(n);
                self.descendants(n, &mut out);
            }
            Axis::FollowingSibling | Axis::PrecedingSibling => {
                if n.attr.is_none()
                    && let Some(p) = self.parent(n)
                {
                    let all = self.children(p);
                    if let Some(i) = all.iter().position(|&c| c == n) {
                        if axis == Axis::FollowingSibling {
                            out.extend_from_slice(&all[i + 1..]);
                        } else {
                            out.extend(all[..i].iter().rev());
                        }
                    }
                }
            }
            Axis::Following => {
                if n.attr.is_some() {
                    self.descendants(XNode { id: n.id, attr: None }, &mut out);
                }
                let mut a = Some(XNode { id: n.id, attr: None });
                while let Some(x) = a {
                    for s in self.axis(x, Axis::FollowingSibling) {
                        out.push(s);
                        self.descendants(s, &mut out);
                    }
                    a = self.parent(x);
                }
            }
            Axis::Preceding => {
                let mut a = Some(XNode { id: n.id, attr: None });
                while let Some(x) = a {
                    for s in self.axis(x, Axis::PrecedingSibling) {
                        let mut sub = vec![s];
                        self.descendants(s, &mut sub);
                        out.extend(sub.into_iter().rev());
                    }
                    a = self.parent(x);
                }
            }
            Axis::Namespace => {}
        }
        out
    }

    fn matches(&self, n: XNode, axis: Axis, test: &Test) -> bool {
        let Some(node) = self.doc.get_node(n.id) else { return false };
        match test {
            Test::Node => true,
            Test::Text => n.attr.is_none() && matches!(node.data, NodeData::Text(_)),
            Test::Comment => n.attr.is_none() && matches!(node.data, NodeData::Comment { .. }),
            Test::Pi => false,
            Test::Name(prefix, local) => {
                let Some(e) = node.element_data() else { return false };
                // A name test selects the axis's principal node type.
                let name = match n.attr {
                    Some(i) => &e.attrs()[i].name,
                    None if axis != Axis::Attribute => &e.name,
                    None => return false,
                };
                let ns: &str = &name.ns;
                let html = ns == "http://www.w3.org/1999/xhtml";
                let in_ns = match prefix.as_deref() {
                    None => html || ns.is_empty(),
                    Some("svg") => ns == "http://www.w3.org/2000/svg",
                    Some("math") => ns == "http://www.w3.org/1998/Math/MathML",
                    Some("xlink") => ns == "http://www.w3.org/1999/xlink",
                    Some("xml") => ns == "http://www.w3.org/XML/1998/namespace",
                    Some(_) => html,
                };
                local == "*" && (prefix.is_none() || in_ns) || in_ns && if html { (*name.local).eq_ignore_ascii_case(local) } else { &*name.local == local.as_str() }
            }
        }
    }

    fn string_of(&self, n: XNode) -> String {
        let Some(node) = self.doc.get_node(n.id) else { return String::new() };
        if let Some(i) = n.attr {
            return node.element_data().map(|e| e.attrs()[i].value.clone()).unwrap_or_default();
        }
        match &node.data {
            NodeData::Text(t) => t.content.clone(),
            NodeData::Comment { contents, .. } => contents.clone(),
            _ => {
                let mut all = Vec::new();
                self.descendants(n, &mut all);
                let texts = all.iter().filter_map(|d| match &self.doc.get_node(d.id)?.data {
                    NodeData::Text(t) => Some(t.content.as_str()),
                    _ => None,
                });
                texts.collect()
            }
        }
    }

    /// Sort into document order and drop duplicates.
    fn order(&self, nodes: &mut Vec<XNode>) {
        if nodes.len() < 2 {
            return;
        }
        // The key is the path of child positions from the root; attributes sort before children.
        let mut index = std::collections::HashMap::new();
        let mut key = |n: XNode| {
            let mut path = Vec::new();
            let mut at = XNode { id: n.id, attr: None };
            while let Some(p) = self.parent(at) {
                let kids = index.entry(p.id).or_insert_with(|| {
                    self.children(p).iter().enumerate().map(|(i, c)| (c.id, i)).collect::<std::collections::HashMap<_, _>>()
                });
                path.push((1u8, kids.get(&at.id).copied().unwrap_or(0)));
                at = p;
            }
            path.reverse();
            if let Some(i) = n.attr {
                path.push((0, i));
            }
            path
        };
        nodes.sort_by_cached_key(|&n| key(n));
        nodes.dedup();
    }

    fn boolean(&self, v: &Value) -> bool {
        match v {
            Value::Nodes(n) => !n.is_empty(),
            Value::Num(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            Value::Bool(b) => *b,
        }
    }

    fn string(&self, v: &Value) -> String {
        match v {
            Value::Nodes(n) => n.first().map(|&n| self.string_of(n)).unwrap_or_default(),
            Value::Num(n) => number_string(*n),
            Value::Str(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
        }
    }

    fn number(&self, v: &Value) -> f64 {
        match v {
            Value::Num(n) => *n,
            Value::Bool(b) => *b as u8 as f64,
            _ => string_number(&self.string(v)),
        }
    }

    fn compare(&self, op: &str, l: &Value, r: &Value) -> bool {
        // A node-set compares true if any of its nodes does.
        let each = |v: &Value| match v {
            Value::Nodes(n) => Some(n.iter().map(|&n| Value::Str(self.string_of(n))).collect::<Vec<_>>()),
            _ => None,
        };
        match (l, r) {
            (Value::Nodes(_), Value::Bool(_)) | (Value::Bool(_), Value::Nodes(_)) => {
                self.compare(op, &Value::Bool(self.boolean(l)), &Value::Bool(self.boolean(r)))
            }
            (Value::Nodes(_), _) => each(l).is_some_and(|v| v.iter().any(|x| self.compare(op, x, r))),
            (_, Value::Nodes(_)) => each(r).is_some_and(|v| v.iter().any(|x| self.compare(op, l, x))),
            _ if op == "=" || op == "!=" => {
                let eq = if matches!(l, Value::Bool(_)) || matches!(r, Value::Bool(_)) {
                    self.boolean(l) == self.boolean(r)
                } else if matches!(l, Value::Num(_)) || matches!(r, Value::Num(_)) {
                    self.number(l) == self.number(r)
                } else {
                    self.string(l) == self.string(r)
                };
                eq == (op == "=")
            }
            _ => {
                let (a, b) = (self.number(l), self.number(r));
                match op {
                    "<" => a < b,
                    "<=" => a <= b,
                    ">" => a > b,
                    _ => a >= b,
                }
            }
        }
    }

    fn nodes(&self, e: &Expr, ctx: XNode, pos: usize, size: usize) -> Result<Vec<XNode>, String> {
        match self.eval(e, ctx, pos, size)? {
            Value::Nodes(n) => Ok(n),
            _ => Err("the expression does not select nodes".into()),
        }
    }

    /// Keep the nodes a predicate accepts; positions count in the list's order.
    fn filter(&self, mut nodes: Vec<XNode>, preds: &[Expr]) -> Result<Vec<XNode>, String> {
        for p in preds {
            let size = nodes.len();
            let mut kept = Vec::new();
            for (i, &n) in nodes.iter().enumerate() {
                let keep = match self.eval(p, n, i + 1, size)? {
                    Value::Num(want) => want == (i + 1) as f64,
                    v => self.boolean(&v),
                };
                if keep {
                    kept.push(n);
                }
            }
            nodes = kept;
        }
        Ok(nodes)
    }

    fn eval(&self, e: &Expr, ctx: XNode, pos: usize, size: usize) -> Result<Value, String> {
        let ev = |e| self.eval(e, ctx, pos, size);
        Ok(match e {
            Expr::Or(a, b) => Value::Bool(self.boolean(&ev(a)?) || self.boolean(&ev(b)?)),
            Expr::And(a, b) => Value::Bool(self.boolean(&ev(a)?) && self.boolean(&ev(b)?)),
            Expr::Compare(op, a, b) => Value::Bool(self.compare(op, &ev(a)?, &ev(b)?)),
            Expr::Arith(op, a, b) => {
                let (a, b) = (self.number(&ev(a)?), self.number(&ev(b)?));
                Value::Num(match *op {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "div" => a / b,
                    _ => a % b,
                })
            }
            Expr::Neg(a) => Value::Num(-self.number(&ev(a)?)),
            Expr::Union(a, b) => {
                let mut n = self.nodes(a, ctx, pos, size)?;
                n.extend(self.nodes(b, ctx, pos, size)?);
                self.order(&mut n);
                Value::Nodes(n)
            }
            Expr::Literal(s) => Value::Str(s.clone()),
            Expr::Number(n) => Value::Num(*n),
            Expr::Filter(a, preds) => match ev(a)? {
                Value::Nodes(n) => Value::Nodes(self.filter(n, preds)?),
                _ => return Err("a predicate needs a node-set".into()),
            },
            Expr::Path(start, absolute, steps) => {
                let mut set = match start {
                    Some(s) => self.nodes(s, ctx, pos, size)?,
                    None if *absolute => vec![XNode { id: self.doc.root_node().id, attr: None }],
                    None => vec![ctx],
                };
                for step in steps {
                    let mut next = Vec::new();
                    for &n in &set {
                        let mut found = self.axis(n, step.axis);
                        found.retain(|&m| self.matches(m, step.axis, &step.test));
                        next.extend(self.filter(found, &step.preds)?);
                    }
                    self.order(&mut next);
                    set = next;
                }
                Value::Nodes(set)
            }
            Expr::Call(name, args) => self.call(name, args, ctx, pos, size)?,
        })
    }

    fn call(&self, name: &str, args: &[Expr], ctx: XNode, pos: usize, size: usize) -> Result<Value, String> {
        let v = args.iter().map(|a| self.eval(a, ctx, pos, size)).collect::<Result<Vec<_>, _>>()?;
        let s = |i: usize| self.string(&v[i]);
        // The string functions default to the context node's string-value.
        let own = || v.first().map_or_else(|| self.string_of(ctx), |a| self.string(a));
        let target = || match v.first() {
            None => Ok(Some(ctx)),
            Some(Value::Nodes(n)) => Ok(n.first().copied()),
            _ => Err(format!("{name}() needs a node-set")),
        };
        let node_name = |n: Option<XNode>| {
            let n = n?;
            let e = self.doc.get_node(n.id)?.element_data()?;
            Some(match n.attr {
                Some(i) => e.attrs()[i].name.clone(),
                None => e.name.clone(),
            })
        };
        Ok(match name {
            "last" => Value::Num(size as f64),
            "position" => Value::Num(pos as f64),
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "not" => Value::Bool(!self.boolean(&v[0])),
            "boolean" => Value::Bool(self.boolean(&v[0])),
            "number" => Value::Num(v.first().map_or_else(|| string_number(&self.string_of(ctx)), |a| self.number(a))),
            "floor" => Value::Num(self.number(&v[0]).floor()),
            "ceiling" => Value::Num(self.number(&v[0]).ceil()),
            "round" => Value::Num((self.number(&v[0]) + 0.5).floor()),
            "count" | "sum" => match &v[0] {
                Value::Nodes(n) if name == "count" => Value::Num(n.len() as f64),
                Value::Nodes(n) => Value::Num(n.iter().map(|&n| string_number(&self.string_of(n))).sum()),
                _ => return Err(format!("{name}() needs a node-set")),
            },
            "id" => {
                let wanted = match &v[0] {
                    Value::Nodes(n) => n.iter().map(|&n| self.string_of(n)).collect::<Vec<_>>().join(" "),
                    _ => s(0),
                };
                let mut all = Vec::new();
                self.descendants(XNode { id: self.doc.root_node().id, attr: None }, &mut all);
                all.retain(|n| {
                    let id = self.doc.get_node(n.id).and_then(|x| x.element_data()).and_then(|e| e.attrs().iter().find(|a| &*a.name.local == "id"));
                    id.is_some_and(|a| wanted.split_ascii_whitespace().any(|w| w == a.value))
                });
                Value::Nodes(all)
            }
            "local-name" => Value::Str(node_name(target()?).map(|q| q.local.to_string()).unwrap_or_default()),
            "namespace-uri" => Value::Str(node_name(target()?).map(|q| q.ns.to_string()).unwrap_or_default()),
            "name" => Value::Str(node_name(target()?).map(|q| q.prefix.as_ref().map_or_else(|| q.local.to_string(), |p| format!("{p}:{}", q.local))).unwrap_or_default()),
            "string" => Value::Str(own()),
            "string-length" => Value::Num(own().chars().count() as f64),
            "normalize-space" => Value::Str(own().split_ascii_whitespace().collect::<Vec<_>>().join(" ")),
            "concat" => Value::Str((0..v.len()).map(s).collect()),
            "starts-with" => Value::Bool(s(0).starts_with(&s(1))),
            "contains" => Value::Bool(s(0).contains(&s(1))),
            "substring-before" => Value::Str(s(0).split_once(&s(1)).map(|p| p.0.to_string()).unwrap_or_default()),
            "substring-after" => Value::Str(s(0).split_once(&s(1)).map(|p| p.1.to_string()).unwrap_or_default()),
            "substring" => {
                // Positions start at 1 and are rounded; NaN selects nothing.
                let from = (self.number(&v[1]) + 0.5).floor();
                let to = v.get(2).map_or(f64::INFINITY, |l| from + (self.number(l) + 0.5).floor());
                let keep = |i: usize| (i as f64 + 1.0) >= from && (i as f64 + 1.0) < to;
                Value::Str(s(0).chars().enumerate().filter(|&(i, _)| keep(i)).map(|(_, c)| c).collect())
            }
            "translate" => {
                let (from, to): (Vec<char>, Vec<char>) = (s(1).chars().collect(), s(2).chars().collect());
                let map = |c: char| from.iter().position(|&f| f == c).map_or(Some(c), |i| to.get(i).copied());
                Value::Str(s(0).chars().filter_map(map).collect())
            }
            "lang" => {
                let want = s(0).to_ascii_lowercase();
                let mut at = Some(XNode { id: ctx.id, attr: None });
                let mut found = false;
                while let Some(n) = at {
                    let lang = self.doc.get_node(n.id).and_then(|x| x.element_data()).and_then(|e| e.attrs().iter().find(|a| &*a.name.local == "lang"));
                    if let Some(a) = lang {
                        let have = a.value.to_ascii_lowercase();
                        found = have == want || have.starts_with(&format!("{want}-"));
                        break;
                    }
                    at = self.parent(n);
                }
                Value::Bool(found)
            }
            _ => return Err(format!("unknown function {name}()")),
        })
    }
}

fn number_string(n: f64) -> String {
    if n.is_infinite() {
        if n > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else if n == 0.0 {
        "0".into()
    } else {
        n.to_string()
    }
}

/// XPath's string to number: optional minus, digits with an optional point; else NaN.
fn string_number(s: &str) -> f64 {
    let t = s.trim_matches([' ', '\t', '\r', '\n']);
    let ok = !t.is_empty() && t.strip_prefix('-').unwrap_or(t).bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if ok { t.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

fn evaluate(doc: &BaseDocument, context: NodeId, attribute: &str, src: &str) -> Result<String, String> {
    let ev = Eval { doc };
    let attr = (!attribute.is_empty())
        .then(|| doc.get_node(context)?.element_data()?.attrs().iter().position(|a| &*a.name.local == attribute))
        .flatten();
    let v = ev.eval(&parse(src)?, XNode { id: context, attr }, 1, 1)?;
    Ok(match v {
        Value::Num(n) => format!("n{}", number_string(n)),
        Value::Str(s) => format!("s{s}"),
        Value::Bool(b) => format!("b{}", b as u8),
        Value::Nodes(nodes) => {
            let mut out = String::from("N");
            for n in nodes {
                out.push('\n');
                out.push_str(&crate::jsdom::to_js(n.id).to_string());
                if let (Some(i), Some(e)) = (n.attr, doc.get_node(n.id).and_then(|x| x.element_data())) {
                    out.push('\u{1}');
                    out.push_str(&e.attrs()[i].name.local);
                }
            }
            out
        }
    })
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let arg = |i: usize| a.get(i).unwrap_or(&Arg::None);
    match op {
        1240 => {
            // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
            let doc = unsafe { &(*p).doc };
            let id = arg(0).num();
            if id < 0.0 {
                return match parse(arg(2).str()) {
                    Ok(_) => Ret::Undef,
                    Err(e) => Ret::Throw(format!("SyntaxError: {e}")),
                };
            }
            let context = if id <= 0.0 { doc.root_node().id } else { NodeId::from_u64(id as u64) };
            match evaluate(doc, context, arg(1).str(), arg(2).str()) {
                Ok(s) => Ret::Str(s),
                Err(e) => Ret::Throw(format!("SyntaxError: {e}")),
            }
        }
        _ => Ret::Throw(format!("unknown xpath op {op}")),
    }
}
