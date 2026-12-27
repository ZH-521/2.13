//! MSFS behaviour XML: the template expander.
//!
//! A SimObject's model XML can carry a `<Behaviors>` section that calls
//! templates (its own, or a library's through `<Include RelativeFile>`). Those
//! templates end in a handful of primitives: `ASOBO_GT_Update` (RPN code that
//! runs every tick), `ASOBO_GT_Anim_Code` (drives a clip), and
//! `ASOBO_GT_Material_Emissive_Code` / `ASOBO_GT_Visibility_Code` (drive a
//! node). [`primitives`] expands the templates and lists those primitives in
//! document order with their parameters substituted; nothing here evaluates the
//! RPN code.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Deepest template call chain.
const MAX_DEPTH: usize = 32;
/// Loop iterations over the whole expansion.
const MAX_ITERATIONS: usize = 10_000;
/// Bytes of substituted text over the whole expansion.
const MAX_TEXT: usize = 1 << 20;
/// Deepest include chain.
const MAX_INCLUDE_DEPTH: usize = 8;

/// What a primitive does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimitiveKind {
    Update,
    AnimCode,
    EmissiveCode,
    VisibilityCode,
}

/// One primitive reached by the expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Primitive {
    pub kind: PrimitiveKind,
    /// The node name of the enclosing `<Component Node>`, if any.
    pub node: Option<String>,
    /// The primitive's child elements' text after substitution, by element name.
    pub params: BTreeMap<String, String>,
}

/// An owned copy of an XML element: its tag, attributes, own text and element
/// children. Template bodies are kept in this form.
#[derive(Debug, Clone, Default)]
struct El {
    tag: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<El>,
}

impl El {
    fn from_node(n: roxmltree::Node) -> El {
        let mut el = El {
            tag: n.tag_name().name().to_string(),
            attrs: n
                .attributes()
                .map(|a| (a.name().to_string(), a.value().to_string()))
                .collect(),
            ..El::default()
        };
        for c in n.children() {
            if c.is_element() {
                el.children.push(El::from_node(c));
            } else if c.is_text() {
                el.text.push_str(c.text().unwrap_or(""));
            }
        }
        el
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, tag: &str) -> Option<&El> {
        self.children.iter().find(|c| c.tag == tag)
    }
}

/// Every template and macro the model XML and its includes define.
#[derive(Default)]
struct Defs {
    templates: HashMap<String, El>,
    macros: HashMap<String, String>,
}

/// Parse an XML text; when the whole document is not well-formed, retry on the
/// text between `<Behaviors>` and `</Behaviors>` alone.
fn parse_tree(xml: &str) -> Result<El, String> {
    if let Ok(doc) = roxmltree::Document::parse(xml) {
        return Ok(El::from_node(doc.root_element()));
    }
    let slice =
        behaviors_slice(xml).ok_or_else(|| "behaviour XML is not well-formed".to_string())?;
    let wrapped = format!("<Behaviors>{slice}</Behaviors>");
    match roxmltree::Document::parse(&wrapped) {
        Ok(doc) => Ok(El::from_node(doc.root_element())),
        Err(e) => Err(format!("behaviour XML is not well-formed: {e}")),
    }
}

/// The text between the `<Behaviors ...>` open tag and the last `</Behaviors>`.
fn behaviors_slice(xml: &str) -> Option<&str> {
    let mut from = 0;
    let start = loop {
        let at = from + xml[from..].find("<Behaviors")?;
        let next = xml[at + "<Behaviors".len()..].chars().next();
        if matches!(next, Some('>') | Some('/')) || next.is_some_and(char::is_whitespace) {
            break at;
        }
        from = at + 1;
    };
    let open_end = start + xml[start..].find('>')? + 1;
    if xml[start..open_end].ends_with("/>") {
        return None;
    }
    let end = xml.rfind("</Behaviors>")?;
    (end >= open_end).then(|| &xml[open_end..end])
}

/// Walk `el` in document order, taking every Template and Macro and following
/// every `<Include RelativeFile>`; `text` collects the XML text of each include
/// read (the caller starts it with the model's own).
fn collect(
    el: &El,
    home: Option<&Path>,
    defs: &mut Defs,
    text: &mut String,
    include_depth: usize,
    seen: &mut HashSet<PathBuf>,
) {
    for c in &el.children {
        match c.tag.as_str() {
            "Template" => {
                if let Some(name) = c.attr("Name") {
                    defs.templates.insert(name.to_string(), c.clone());
                }
            }
            "Macro" => {
                if let Some(name) = c.attr("Name") {
                    defs.macros
                        .insert(name.to_string(), c.text.trim().to_string());
                }
            }
            "Include" => {
                let (Some(rel), Some(base)) = (c.attr("RelativeFile"), home) else {
                    continue;
                };
                if include_depth >= MAX_INCLUDE_DEPTH {
                    continue;
                }
                let path = base.join(rel.replace('\\', "/"));
                if !seen.insert(path.clone()) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let inc = String::from_utf8_lossy(&bytes);
                let inc = inc.trim_start_matches('\u{feff}');
                let Ok(doc) = roxmltree::Document::parse(inc) else {
                    continue;
                };
                text.push('\n');
                text.push_str(inc);
                let root = El::from_node(doc.root_element());
                let inc_home = path.parent().map(Path::to_path_buf);
                collect(
                    &root,
                    inc_home.as_deref().or(home),
                    defs,
                    text,
                    include_depth + 1,
                    seen,
                );
            }
            _ => collect(c, home, defs, text, include_depth, seen),
        }
    }
}

type Scope = HashMap<String, String>;

fn is_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Replace every `#NAME#` whose name is set; an unset one is left as it is.
fn subst_params(text: &str, scope: &Scope) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(p) = rest.find('#') {
        out.push_str(&rest[..p]);
        let after = &rest[p + 1..];
        if let Some(q) = after.find('#') {
            let name = &after[..q];
            if is_ident(name) {
                match scope.get(name) {
                    Some(v) => out.push_str(v),
                    None => {
                        out.push('#');
                        out.push_str(name);
                        out.push('#');
                    }
                }
                rest = &after[q + 1..];
                continue;
            }
        }
        out.push('#');
        rest = after;
    }
    out.push_str(rest);
    out
}

struct Expander<'a> {
    defs: &'a Defs,
    iterations: usize,
    bytes: usize,
    out: Vec<Primitive>,
}

impl Expander<'_> {
    /// `#P#` first, then `@Macro`, a macro body substituted the same way.
    fn subst(&mut self, text: &str, scope: &Scope, depth: usize) -> Result<String, String> {
        let s = subst_params(text, scope);
        if !s.contains('@') {
            return self.account(s);
        }
        let defs = self.defs;
        let mut out = String::with_capacity(s.len());
        let mut rest = s.as_str();
        while let Some(p) = rest.find('@') {
            out.push_str(&rest[..p]);
            let after = &rest[p + 1..];
            let len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            let name = &after[..len];
            match defs.macros.get(name) {
                Some(body) if len > 0 => {
                    if depth >= MAX_DEPTH {
                        return Err(format!("macro depth limit {MAX_DEPTH} reached at @{name}"));
                    }
                    let body = self.subst(body, scope, depth + 1)?;
                    out.push_str(&body);
                }
                _ => {
                    out.push('@');
                    out.push_str(name);
                }
            }
            rest = &after[len..];
        }
        out.push_str(rest);
        self.account(out)
    }

    fn account(&mut self, s: String) -> Result<String, String> {
        self.bytes += s.len();
        if self.bytes > MAX_TEXT {
            return Err("expanded text limit of 1 MB reached".to_string());
        }
        Ok(s)
    }

    fn attr(
        &mut self,
        el: &El,
        name: &str,
        scope: &Scope,
        depth: usize,
    ) -> Result<Option<String>, String> {
        match el.attr(name) {
            Some(v) => Ok(Some(self.subst(v, scope, depth)?)),
            None => Ok(None),
        }
    }

    /// A parameter that is set and not empty.
    fn valid(scope: &Scope, name: &str) -> bool {
        scope.get(name).is_some_and(|v| !v.trim().is_empty())
    }

    /// Does a Case or Condition element hold? `Valid` or a lone `Check` tests
    /// that the parameter is set and not empty; `Check` with `Match` compares.
    fn holds(&mut self, el: &El, scope: &Scope, depth: usize) -> Result<bool, String> {
        if let Some(v) = self.attr(el, "Valid", scope, depth)? {
            return Ok(Self::valid(scope, &v));
        }
        let Some(check) = self.attr(el, "Check", scope, depth)? else {
            return Ok(false);
        };
        match self.attr(el, "Match", scope, depth)? {
            Some(m) => Ok(scope.get(&check).is_some_and(|v| v.trim() == m.trim())),
            None => Ok(Self::valid(scope, &check)),
        }
    }

    /// The branch a Switch or Condition takes, if any.
    fn branch<'e>(
        &mut self,
        el: &'e El,
        scope: &Scope,
        depth: usize,
    ) -> Result<Option<&'e El>, String> {
        if el.tag == "Switch" {
            for c in &el.children {
                if c.tag == "Case" && self.holds(c, scope, depth)? {
                    return Ok(Some(c));
                }
            }
            return Ok(el.child("Default"));
        }
        let taken = self.holds(el, scope, depth)?;
        Ok(el.child(if taken { "True" } else { "False" }))
    }

    fn expand_children(
        &mut self,
        el: &El,
        scope: &mut Scope,
        node: &Option<String>,
        depth: usize,
    ) -> Result<(), String> {
        for c in &el.children {
            self.expand_one(c, scope, node, depth)?;
        }
        Ok(())
    }

    fn expand_one(
        &mut self,
        el: &El,
        scope: &mut Scope,
        node: &Option<String>,
        depth: usize,
    ) -> Result<(), String> {
        match el.tag.as_str() {
            "UseTemplate" => self.use_template(el, scope, node, depth),
            "Parameters" => {
                let over = el
                    .attr("Type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("override"));
                self.set_params(el, scope, over, depth)
            }
            "Switch" | "Condition" => {
                if let Some(b) = self.branch(el, scope, depth)? {
                    self.expand_children(b, scope, node, depth)?;
                }
                Ok(())
            }
            "Loop" => self.run_loop(el, scope, node, depth),
            "Component" => {
                let own = self
                    .attr(el, "Node", scope, depth)?
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty());
                let inner = own.or_else(|| node.clone());
                self.expand_children(el, scope, &inner, depth)
            }
            _ => Ok(()),
        }
    }

    /// The children of a `<Parameters>` block (or of a branch inside one) as
    /// parameter definitions: unset ones only for Default, always for Override.
    fn set_params(
        &mut self,
        el: &El,
        scope: &mut Scope,
        over: bool,
        depth: usize,
    ) -> Result<(), String> {
        for c in &el.children {
            match c.tag.as_str() {
                "Switch" | "Condition" => {
                    if let Some(b) = self.branch(c, scope, depth)? {
                        self.set_params(b, scope, over, depth)?;
                    }
                }
                name => {
                    if over || !scope.contains_key(name) {
                        let v = self.subst(c.text.trim(), scope, depth)?;
                        scope.insert(name.to_string(), v.trim().to_string());
                    }
                }
            }
        }
        Ok(())
    }

    fn use_template(
        &mut self,
        el: &El,
        scope: &mut Scope,
        node: &Option<String>,
        depth: usize,
    ) -> Result<(), String> {
        let name = self.attr(el, "Name", scope, depth)?.unwrap_or_default();
        // The arguments are read in the caller's scope, before the call.
        let mut args: Vec<(String, String)> = Vec::new();
        for a in &el.children {
            let v = self.subst(a.text.trim(), scope, depth)?;
            args.push((a.tag.clone(), v.trim().to_string()));
        }
        let kind = match name.as_str() {
            "ASOBO_GT_Update" => Some(PrimitiveKind::Update),
            "ASOBO_GT_Anim_Code" => Some(PrimitiveKind::AnimCode),
            "ASOBO_GT_Material_Emissive_Code" => Some(PrimitiveKind::EmissiveCode),
            "ASOBO_GT_Visibility_Code" => Some(PrimitiveKind::VisibilityCode),
            _ => None,
        };
        if let Some(kind) = kind {
            if matches!(
                kind,
                PrimitiveKind::EmissiveCode | PrimitiveKind::VisibilityCode
            ) && node.is_none()
            {
                return Err(format!("{name} reached with no node in force"));
            }
            self.out.push(Primitive {
                kind,
                node: node.clone(),
                params: args.into_iter().collect(),
            });
            return Ok(());
        }
        let defs = self.defs;
        let Some(tpl) = defs.templates.get(&name) else {
            return Ok(());
        };
        if depth + 1 > MAX_DEPTH {
            return Err(format!(
                "template depth limit {MAX_DEPTH} reached at {name}"
            ));
        }
        let mut inner = scope.clone();
        inner.extend(args);
        self.expand_children(tpl, &mut inner, node, depth + 1)
    }

    fn run_loop(
        &mut self,
        el: &El,
        scope: &mut Scope,
        node: &Option<String>,
        depth: usize,
    ) -> Result<(), String> {
        let Some(setup) = el.child("Setup") else {
            return Ok(());
        };
        let field = |this: &mut Self, tag: &str| -> Result<String, String> {
            let t = setup.child(tag).map(|c| c.text.trim()).unwrap_or("");
            Ok(this.subst(t, scope, depth)?.trim().to_string())
        };
        let param = field(self, "Param")?;
        let from = field(self, "From")?;
        let to = field(self, "To")?;
        let inc = field(self, "Inc")?;
        let num = |s: &str, what: &str| -> Result<i64, String> {
            s.parse::<i64>()
                .map_err(|_| format!("loop {what} is not a whole number: '{s}'"))
        };
        let from = num(&from, "From")?;
        let to = num(&to, "To")?;
        let inc = if inc.is_empty() { 1 } else { num(&inc, "Inc")? };
        if inc == 0 {
            return Err("loop Inc is 0".to_string());
        }
        let Some(body) = el.child("Do") else {
            return Ok(());
        };
        let saved = scope.get(&param).cloned();
        let mut v = from;
        while (inc > 0 && v <= to) || (inc < 0 && v >= to) {
            self.iterations += 1;
            if self.iterations > MAX_ITERATIONS {
                return Err(format!("loop iteration limit {MAX_ITERATIONS} reached"));
            }
            scope.insert(param.clone(), v.to_string());
            self.expand_children(body, scope, node, depth)?;
            v += inc;
        }
        match saved {
            Some(s) => scope.insert(param, s),
            None => scope.remove(&param),
        };
        Ok(())
    }
}

fn find_behaviors(el: &El) -> Option<&El> {
    el.children.iter().find_map(|c| {
        if c.tag == "Behaviors" {
            Some(c)
        } else {
            find_behaviors(c)
        }
    })
}

/// Expand the model XML's `<Behaviors>` and list the primitives it reaches.
///
/// `home` is the XML's folder, against which `<Include RelativeFile>` resolves;
/// a missing file is skipped, as is `<Include ModelBehaviorFile>` (Asobo's own
/// library is not on disk). Returns an empty list at once when the text holds no
/// `<Behaviors`, and again when the text with its includes holds neither
/// `ASOBO_GT_` nor `SIMULATION TIME`. `Err` names the limit or malformation hit.
pub fn primitives(xml: &str, home: Option<&Path>) -> Result<Vec<Primitive>, String> {
    if !xml.contains("<Behaviors") {
        return Ok(Vec::new());
    }
    let root = parse_tree(xml)?;
    let mut defs = Defs::default();
    let mut text = xml.to_string();
    let mut seen = HashSet::new();
    collect(&root, home, &mut defs, &mut text, 0, &mut seen);
    if !text.contains("ASOBO_GT_") && !text.to_ascii_uppercase().contains("SIMULATION TIME") {
        return Ok(Vec::new());
    }
    let body = if root.tag == "Behaviors" {
        Some(&root)
    } else {
        find_behaviors(&root)
    };
    let Some(body) = body else {
        return Ok(Vec::new());
    };
    let mut ex = Expander {
        defs: &defs,
        iterations: 0,
        bytes: 0,
        out: Vec::new(),
    };
    ex.expand_children(body, &mut Scope::new(), &None, 0)?;
    Ok(ex.out)
}
// ---------------------------------------------------------------------------
// The RPN evaluator (spec D2)
// ---------------------------------------------------------------------------

/// A code the evaluator cannot run: the message names the offending token.
#[derive(Debug, Clone, PartialEq)]
pub struct Unfit(pub String);

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

const REGISTERS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fun {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Min,
    Max,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
    BitAnd,
    BitOr,
    Not,
    Abs,
    Neg,
    Sqrt,
    Cos,
    Sin,
    Tan,
    Acos,
    Asin,
    Atan,
    Near,
    Flr,
    Ceil,
    Int,
}

#[derive(Debug, Clone)]
enum Op {
    Num(f64),
    Fun(Fun),
    Time,
    Read(String),
    Write(String),
    Store(usize),
    StoreKeep(usize),
    Load(usize),
    If(Vec<Op>, Vec<Op>),
}

/// Splits a code into tokens: a parenthesised variable and a quoted string
/// are one token each (spaces and comma included), the rest is split on
/// whitespace.
fn tokenize(code: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if c == '(' {
            while i < chars.len() && chars[i] != ')' {
                i += 1;
            }
            i = (i + 1).min(chars.len());
        } else if c == '\'' || c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != c {
                i += 1;
            }
            i = (i + 1).min(chars.len());
        } else {
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
        }
        out.push(chars[start..i].iter().collect());
    }
    out
}

fn reg_index(rest: &str, tok: &str) -> Result<usize, Unfit> {
    match rest.parse::<usize>() {
        Ok(n) if n < REGISTERS => Ok(n),
        _ => Err(Unfit(format!("unknown token `{tok}`"))),
    }
}

fn fun_of(tok: &str) -> Option<Fun> {
    Some(match tok {
        "+" => Fun::Add,
        "-" => Fun::Sub,
        "*" => Fun::Mul,
        "/" => Fun::Div,
        "%" => Fun::Rem,
        "min" => Fun::Min,
        "max" => Fun::Max,
        "<" => Fun::Lt,
        "<=" => Fun::Le,
        ">" => Fun::Gt,
        ">=" => Fun::Ge,
        "==" => Fun::Eq,
        "!=" => Fun::Ne,
        "and" => Fun::And,
        "or" => Fun::Or,
        "&" => Fun::BitAnd,
        "|" => Fun::BitOr,
        "!" => Fun::Not,
        "abs" => Fun::Abs,
        "neg" => Fun::Neg,
        "sqrt" => Fun::Sqrt,
        "cos" => Fun::Cos,
        "sin" => Fun::Sin,
        "tan" => Fun::Tan,
        "acos" => Fun::Acos,
        "asin" => Fun::Asin,
        "atan" => Fun::Atan,
        "near" => Fun::Near,
        "flr" => Fun::Flr,
        "ceil" => Fun::Ceil,
        "int" => Fun::Int,
        _ => return None,
    })
}

fn variable_op(tok: &str) -> Result<Op, Unfit> {
    let inner = tok
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| Unfit(format!("unknown token `{tok}`")))?
        .trim();
    let (write, body) = match inner.strip_prefix('>') {
        Some(b) => (true, b.trim()),
        None => (false, inner),
    };
    let name = body.split(',').next().unwrap_or("").trim();
    let mut parts = name.splitn(2, ':');
    let prefix = parts.next().unwrap_or("").to_ascii_uppercase();
    let var = parts.next().unwrap_or("").trim();
    match prefix.as_str() {
        "I" | "O" | "L" if !var.is_empty() => {
            let key = format!("{prefix}:{var}");
            Ok(if write { Op::Write(key) } else { Op::Read(key) })
        }
        "E" if !write && var.eq_ignore_ascii_case("SIMULATION TIME") => Ok(Op::Time),
        _ => Err(Unfit(format!("variable `{tok}`"))),
    }
}

fn parse_block(toks: &[String], pos: &mut usize, nested: bool) -> Result<Vec<Op>, Unfit> {
    let mut ops = Vec::new();
    while *pos < toks.len() {
        let tok = toks[*pos].as_str();
        *pos += 1;
        match tok {
            "}" => {
                return if nested {
                    Ok(ops)
                } else {
                    Err(Unfit("unbalanced `}`".to_string()))
                };
            }
            "if{" => {
                let then = parse_block(toks, pos, true)?;
                let els = if toks.get(*pos).map(String::as_str) == Some("els{") {
                    *pos += 1;
                    parse_block(toks, pos, true)?
                } else {
                    Vec::new()
                };
                ops.push(Op::If(then, els));
            }
            "els{" => return Err(Unfit("`els{` without `if{`".to_string())),
            "pi" => ops.push(Op::Num(std::f64::consts::PI)),
            _ if tok.starts_with('(') => ops.push(variable_op(tok)?),
            _ if tok.starts_with('\'') || tok.starts_with('"') => {
                return Err(Unfit(format!("string literal {tok}")));
            }
            _ => {
                if let Some(f) = fun_of(tok) {
                    ops.push(Op::Fun(f));
                } else if let Some(r) = tok.strip_prefix("sp") {
                    ops.push(Op::Store(reg_index(r, tok)?));
                } else if let Some(r) = tok.strip_prefix('s') {
                    ops.push(Op::StoreKeep(reg_index(r, tok)?));
                } else if let Some(r) = tok.strip_prefix('l') {
                    ops.push(Op::Load(reg_index(r, tok)?));
                } else if tok.chars().next().is_some_and(|c| {
                    c.is_ascii_digit() || c == '-' || c == '+' || c == '.'
                }) && tok.chars().last().is_some_and(|c| c.is_ascii_digit() || c == '.')
                {
                    match tok.parse::<f64>() {
                        Ok(n) if n.is_finite() => ops.push(Op::Num(n)),
                        _ => return Err(Unfit(format!("unknown token `{tok}`"))),
                    }
                } else {
                    return Err(Unfit(format!("unknown token `{tok}`")));
                }
            }
        }
    }
    if nested {
        Err(Unfit("unclosed `if{`".to_string()))
    } else {
        Ok(ops)
    }
}

fn compile(code: &str) -> Result<Vec<Op>, Unfit> {
    let toks = tokenize(code);
    let mut pos = 0;
    parse_block(&toks, &mut pos, false)
}

/// Scans every token of a code before any run, so a variable in a branch
/// never taken still makes the model unfit.
pub fn check(code: &str) -> Result<(), Unfit> {
    compile(code).map(|_| ())
}

fn truth(b: bool) -> f64 {
    if b {
        1.0
    } else {
        0.0
    }
}

/// The evaluator's state: the local variables (kept across runs) and the 50
/// registers (reset at each run).
#[derive(Clone)]
pub struct Machine {
    locals: HashMap<String, f64>,
    regs: [f64; REGISTERS],
}

impl Default for Machine {
    fn default() -> Self {
        Machine {
            locals: HashMap::new(),
            regs: [0.0; REGISTERS],
        }
    }
}

impl Machine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs one code at simulation time `time_s`; the stack's top at the end
    /// is the result (0 when empty). Registers start at 0, locals persist.
    pub fn run(&mut self, code: &str, time_s: f64) -> Result<f64, Unfit> {
        let ops = compile(code)?;
        self.regs = [0.0; REGISTERS];
        let mut stack: Vec<f64> = Vec::new();
        self.exec(&ops, time_s, &mut stack);
        Ok(stack.last().copied().unwrap_or(0.0))
    }

    fn exec(&mut self, ops: &[Op], t: f64, st: &mut Vec<f64>) {
        fn pop(st: &mut Vec<f64>) -> f64 {
            st.pop().unwrap_or(0.0)
        }
        for op in ops {
            match op {
                Op::Num(n) => st.push(*n),
                Op::Time => st.push(t),
                Op::Read(k) => st.push(self.locals.get(k).copied().unwrap_or(0.0)),
                Op::Write(k) => {
                    let v = pop(st);
                    self.locals.insert(k.clone(), v);
                }
                Op::Store(i) => self.regs[*i] = pop(st),
                Op::StoreKeep(i) => self.regs[*i] = st.last().copied().unwrap_or(0.0),
                Op::Load(i) => st.push(self.regs[*i]),
                Op::If(then, els) => {
                    if pop(st) != 0.0 {
                        self.exec(then, t, st);
                    } else {
                        self.exec(els, t, st);
                    }
                }
                Op::Fun(f) => match f {
                    Fun::Not => {
                        let a = pop(st);
                        st.push(truth(a == 0.0));
                    }
                    Fun::Abs
                    | Fun::Neg
                    | Fun::Sqrt
                    | Fun::Cos
                    | Fun::Sin
                    | Fun::Tan
                    | Fun::Acos
                    | Fun::Asin
                    | Fun::Atan
                    | Fun::Near
                    | Fun::Flr
                    | Fun::Ceil
                    | Fun::Int => {
                        let a = pop(st);
                        st.push(match f {
                            Fun::Abs => a.abs(),
                            Fun::Neg => -a,
                            Fun::Sqrt => a.sqrt(),
                            Fun::Cos => a.cos(),
                            Fun::Sin => a.sin(),
                            Fun::Tan => a.tan(),
                            Fun::Acos => a.acos(),
                            Fun::Asin => a.asin(),
                            Fun::Atan => a.atan(),
                            Fun::Near => a.round(),
                            Fun::Flr => a.floor(),
                            Fun::Ceil => a.ceil(),
                            _ => a.trunc(),
                        });
                    }
                    _ => {
                        let b = pop(st);
                        let a = pop(st);
                        st.push(match f {
                            Fun::Add => a + b,
                            Fun::Sub => a - b,
                            Fun::Mul => a * b,
                            Fun::Div => {
                                if b == 0.0 {
                                    0.0
                                } else {
                                    a / b
                                }
                            }
                            Fun::Rem => {
                                if b == 0.0 {
                                    0.0
                                } else {
                                    a % b
                                }
                            }
                            Fun::Min => a.min(b),
                            Fun::Max => a.max(b),
                            Fun::Lt => truth(a < b),
                            Fun::Le => truth(a <= b),
                            Fun::Gt => truth(a > b),
                            Fun::Ge => truth(a >= b),
                            Fun::Eq => truth(a == b),
                            Fun::Ne => truth(a != b),
                            Fun::And => truth(a != 0.0 && b != 0.0),
                            Fun::Or => truth(a != 0.0 || b != 0.0),
                            Fun::BitAnd => f64::from((a as i32) & (b as i32)),
                            _ => f64::from((a as i32) | (b as i32)),
                        });
                    }
                },
            }
        }
    }
}


// ---------------------------------------------------------------------------
// Sampling, period and drives
// ---------------------------------------------------------------------------

/// Samples per second of the sampling grid.
const SAMPLE_HZ: f64 = 120.0;
/// Samples over the whole window (60 s).
const SAMPLES: usize = 7200;
/// Two outputs this close count as equal in the period search.
const PERIOD_TOL: f64 = 1e-6;
/// A window edge is bisected until its bracket is this narrow (seconds).
const EDGE_TOL: f64 = 1e-7;

/// What hides a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HideKind {
    /// An emissive multiplier under 1.
    Emissive,
    /// A visibility code of 0.
    Visibility,
}

/// A clip driven by `ASOBO_GT_Anim_Code`: one frame per sample over
/// `0 ..= period`, each in 0..=1 of the clip's span, the last equal to the first.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimDrive {
    pub clip: String,
    pub frames: Vec<f32>,
}

/// A node hidden during `hidden` (seconds within the loop, ascending,
/// disjoint). `(0, period)` alone means "never shown".
#[derive(Debug, Clone, PartialEq)]
pub struct HideDrive {
    pub node: String,
    pub kind: HideKind,
    pub hidden: Vec<(f32, f32)>,
}

/// The time-driven part of a model's behaviour, sampled over one period.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockDrives {
    pub period_s: f32,
    pub step_s: f32,
    pub anims: Vec<AnimDrive>,
    pub hides: Vec<HideDrive>,
    /// Drives dropped as constants (or never hiding), for the log.
    pub notes: Vec<String>,
}

/// One evaluated output: which primitive, its clip or node, its code.
struct Out<'a> {
    kind: PrimitiveKind,
    name: &'a str,
    code: &'a str,
    len: f64,
}

/// The updates (code, once-only) and the outputs, in document order.
struct Plan<'a> {
    updates: Vec<(&'a str, bool)>,
    outs: Vec<Out<'a>>,
}

/// One sample: the updates (once-only ones at the first sample only), then
/// every output code.
fn sample_at(m: &mut Machine, plan: &Plan, t: f64, first: bool) -> Result<Vec<f64>, String> {
    for (code, once) in &plan.updates {
        if *once && !first {
            continue;
        }
        m.run(code, t).map_err(|u| u.to_string())?;
    }
    let mut v = Vec::with_capacity(plan.outs.len());
    for o in &plan.outs {
        v.push(m.run(o.code, t).map_err(|u| u.to_string())?);
    }
    Ok(v)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= PERIOD_TOL
}

fn is_hidden(kind: PrimitiveKind, v: f64) -> bool {
    if kind == PrimitiveKind::EmissiveCode {
        v < 1.0
    } else {
        v == 0.0
    }
}

/// The hidden windows of output `j` over one period of `k` steps.
fn hide_windows(
    plan: &Plan,
    j: usize,
    k: usize,
    period_s: f32,
    out: &[Vec<f64>],
    snaps: &[Machine],
) -> Result<Vec<(f32, f32)>, String> {
    let kind = plan.outs[j].kind;
    let flag = |i: usize| is_hidden(kind, out[i % k][j]);
    let mut cur: Option<f64> = if flag(0) { Some(0.0) } else { None };
    let mut wins: Vec<(f64, f64)> = Vec::new();
    for (i, snap) in snaps.iter().enumerate().take(k) {
        let (a, b) = (flag(i), flag(i + 1));
        if a == b {
            continue;
        }
        let mut lo = i as f64 / SAMPLE_HZ;
        let mut hi = (i + 1) as f64 / SAMPLE_HZ;
        while hi - lo > EDGE_TOL {
            let mid = (lo + hi) / 2.0;
            let mut m = snap.clone();
            let v = sample_at(&mut m, plan, mid, i == 0)?[j];
            if is_hidden(kind, v) == a {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let edge = (((lo + hi) / 2.0) * 1000.0).round() / 1000.0;
        if b {
            cur = Some(edge);
        } else if let Some(s) = cur.take() {
            wins.push((s, edge));
        }
    }
    let end = period_s as f64;
    if let Some(s) = cur {
        wins.push((s, end));
    }
    Ok(wins
        .into_iter()
        .filter(|(a, b)| b > a)
        .map(|(a, b)| (a as f32, (b.min(end)) as f32))
        .collect())
}

/// Samples the model's time-driven behaviour (spec D3). `Ok(None)` when the
/// XML has no clocked primitive; `Err` with the reason when it has one and
/// cannot be written.
pub fn clock_drives(xml: &str, home: Option<&Path>) -> Result<Option<ClockDrives>, String> {
    let prims = primitives(xml, home)?;
    let mut plan = Plan {
        updates: Vec::new(),
        outs: Vec::new(),
    };
    for p in &prims {
        let get = |k: &str| p.params.get(k).map(String::as_str);
        match p.kind {
            PrimitiveKind::Update => {
                let code = get("UPDATE_CODE").ok_or("an update without UPDATE_CODE")?;
                let once = get("UPDATE_ONCE")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                plan.updates.push((code, once));
            }
            PrimitiveKind::AnimCode => {
                let code = get("ANIM_CODE").ok_or("an Anim_Code without ANIM_CODE")?;
                let name = get("ANIM_NAME").ok_or("an Anim_Code without ANIM_NAME")?;
                let len = match get("ANIM_LENGTH") {
                    None => 100.0,
                    Some(s) => s
                        .parse::<f64>()
                        .ok()
                        .filter(|l| *l > 0.0 && l.is_finite())
                        .ok_or_else(|| format!("ANIM_LENGTH '{s}' is not a positive number"))?,
                };
                plan.outs.push(Out {
                    kind: p.kind,
                    name,
                    code,
                    len,
                });
            }
            PrimitiveKind::EmissiveCode | PrimitiveKind::VisibilityCode => {
                let key = if p.kind == PrimitiveKind::EmissiveCode {
                    "EMISSIVE_CODE"
                } else {
                    "VISIBILITY_CODE"
                };
                let code = get(key).ok_or_else(|| format!("a primitive without {key}"))?;
                let node = p.node.as_deref().ok_or("an Emissive or Visibility without a node")?;
                plan.outs.push(Out {
                    kind: p.kind,
                    name: node,
                    code,
                    len: 1.0,
                });
            }
        }
    }
    if plan.outs.is_empty() {
        return Ok(None);
    }
    for code in plan
        .updates
        .iter()
        .map(|u| u.0)
        .chain(plan.outs.iter().map(|o| o.code))
    {
        check(code).map_err(|u| u.to_string())?;
    }

    // Sample the window; each snapshot is the machine before that sample.
    let mut m = Machine::new();
    let mut snaps: Vec<Machine> = Vec::with_capacity(SAMPLES);
    let mut out: Vec<Vec<f64>> = Vec::with_capacity(SAMPLES);
    for i in 0..SAMPLES {
        snaps.push(m.clone());
        out.push(sample_at(&mut m, &plan, i as f64 / SAMPLE_HZ, i == 0)?);
    }

    let n = plan.outs.len();
    let constant: Vec<bool> = (0..n)
        .map(|j| (0..SAMPLES - 1).all(|i| close(out[i + 1][j], out[i][j])))
        .collect();
    let varying: Vec<usize> = (0..n).filter(|&j| !constant[j]).collect();
    let k = if varying.is_empty() {
        1
    } else {
        (1..=SAMPLES / 2)
            .find(|&k| {
                (0..SAMPLES - k).all(|i| varying.iter().all(|&j| close(out[i + k][j], out[i][j])))
            })
            .ok_or("no period that is a whole multiple of 1/120 s within 30 s")?
    };
    let period_s = (k as f64 / SAMPLE_HZ) as f32;

    let mut anims = Vec::new();
    let mut hides = Vec::new();
    let mut notes = Vec::new();
    for (j, o) in plan.outs.iter().enumerate() {
        match (o.kind, constant[j]) {
            (PrimitiveKind::AnimCode, true) => {
                notes.push(format!("animation '{}' is constant, left as is", o.name));
            }
            (PrimitiveKind::AnimCode, false) => {
                let frame = |i: usize| (out[i % k][j].clamp(0.0, o.len) / o.len) as f32;
                anims.push(AnimDrive {
                    clip: o.name.to_string(),
                    frames: (0..=k).map(frame).collect(),
                });
            }
            (PrimitiveKind::VisibilityCode, true) => {
                if is_hidden(o.kind, out[0][j]) {
                    hides.push(HideDrive {
                        node: o.name.to_string(),
                        kind: HideKind::Visibility,
                        hidden: vec![(0.0, period_s)],
                    });
                } else {
                    notes.push(format!("node '{}' is always visible, left as is", o.name));
                }
            }
            (PrimitiveKind::EmissiveCode, true) => {
                notes.push(format!("glow of '{}' is constant, left as is", o.name));
            }
            (_, false) => {
                let hidden = hide_windows(&plan, j, k, period_s, &out, &snaps)?;
                if hidden.is_empty() {
                    notes.push(format!("node '{}' is never hidden, left as is", o.name));
                } else {
                    let kind = if o.kind == PrimitiveKind::EmissiveCode {
                        HideKind::Emissive
                    } else {
                        HideKind::Visibility
                    };
                    hides.push(HideDrive {
                        node: o.name.to_string(),
                        kind,
                        hidden,
                    });
                }
            }
            (PrimitiveKind::Update, _) => {}
        }
    }
    if anims.is_empty() && hides.is_empty() {
        return Err("behaviour clock not written: every drive is constant".to_string());
    }
    Ok(Some(ClockDrives {
        period_s,
        step_s: (1.0 / SAMPLE_HZ) as f32,
        anims,
        hides,
        notes,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// A hand-made library with the same mechanisms as a real one (a
    /// Default/Override template with a Switch inside its Override block, a
    /// loop calling a Condition template with a Component Node, a macro chain,
    /// a timed update, a clamp-and-map clip driver).
    const LIB: &str = r##"<ModelBehaviors>
<Include ModelBehaviorFile="Stock\Generic.xml" />
<Macro Name="M_ONE">1</Macro>
<Macro Name="M_TWO">@M_ONE 1 +</Macro>
<Macro Name="M_THREE">@M_TWO 1 +</Macro>
<Template Name="PULSE">
  <Parameters Type="Default"><OUT /><TIME>(E:SIMULATION TIME, seconds)</TIME><CYCLE>0.0</CYCLE><WIDTH>1.0</WIDTH><MULT>1</MULT><SHIFT>0.0</SHIFT><LOW>0.0</LOW><HIGH>1.0</HIGH></Parameters>
  <Parameters Type="Override"><Switch>
    <Case Check="SHAPE" Match="sine"><EXPR>l0 2 * pi * 1.0 #WIDTH# / * cos -0.5 * 0.5 +</EXPR></Case>
    <Case Check="SHAPE" Match="saw"><EXPR>l0 #WIDTH# % #WIDTH# /</EXPR></Case>
    <Default><EXPR>1</EXPR></Default>
  </Switch></Parameters>
  <UseTemplate Name="ASOBO_GT_Update"><FREQUENCY>30</FREQUENCY><UPDATE_CODE>#TIME# #SHIFT# + #WIDTH# #MULT# * #CYCLE# max % sp0 l0 #MULT# #WIDTH# * &lt;= if{ #EXPR# #HIGH# #LOW# - * #LOW# + (&gt;#OUT#) } els{ #LOW# (&gt;#OUT#) }</UPDATE_CODE></UseTemplate>
</Template>
<Template Name="GLOW">
  <Parameters Type="Default"><NODE /><GAIN>1</GAIN><MUL>1.0</MUL></Parameters>
  <Condition Valid="NODE">
    <True><Component ID="#NODE#" Node="#NODE#"><UseTemplate Name="ASOBO_GT_Material_Emissive_Code"><EMISSIVE_CODE>#GAIN# #MUL# *</EMISSIVE_CODE><DONT_OVERRIDE_BASE_EMISSIVE>true</DONT_OVERRIDE_BASE_EMISSIVE></UseTemplate></Component></True>
    <False><UseTemplate Name="ASOBO_GT_Material_Emissive_Code"><EMISSIVE_CODE>#GAIN# #MUL# *</EMISSIVE_CODE></UseTemplate></False>
  </Condition>
</Template>
<Template Name="GLOW_LEVELS">
  <Parameters Type="Default"><NODE /><LAST /><FIRST>0</FIRST><GAIN>1</GAIN><MUL>1.0</MUL></Parameters>
  <Loop><Setup><Param>LV</Param><From>#FIRST#</From><To>#LAST#</To><Inc>1</Inc></Setup>
    <Do><UseTemplate Name="GLOW"><NODE>x#LV#_#NODE#</NODE><MUL>#MUL#</MUL></UseTemplate></Do></Loop>
</Template>
<Template Name="CLIP">
  <Parameters Type="Default"><CLIP_NAME /><BLEND /><LO>0.0</LO><HI>1.0</HI><OUT_LO>0</OUT_LO><OUT_HI>100</OUT_HI><ENABLE>1</ENABLE><FALLBACK>0</FALLBACK><PRE /></Parameters>
  <UseTemplate Name="ASOBO_GT_Anim_Code"><ANIM_NAME>#CLIP_NAME#</ANIM_NAME><ANIM_CODE>#PRE# #ENABLE# if{ #LO# #HI# min sp1 #LO# #HI# max sp2 #BLEND# l1 max l2 min sp3 l3 l1 - l2 l1 - / #OUT_HI# #OUT_LO# - * #OUT_LO# + } els{ #FALLBACK# }</ANIM_CODE></UseTemplate>
</Template>
<Template Name="INIT">
  <Parameters Type="Default"><TARGET /><VALUE>@M_THREE</VALUE></Parameters>
  <UseTemplate Name="ASOBO_GT_Update"><UPDATE_ONCE>1</UPDATE_ONCE><UPDATE_CODE>#VALUE# (&gt;#TARGET#)</UPDATE_CODE></UseTemplate>
</Template>
</ModelBehaviors>"##;

    pub(crate) const MODEL: &str = r#"<!-- hand-made fixture --><ModelInfo version="1.1"><LODS><LOD ModelFile="m_LOD0.gltf" minSize="18" /></LODS><Behaviors><Include RelativeFile="..\lib\signals.xml" /><Component ID="C_ROOT"><UseTemplate Name="PULSE"><CYCLE>1.30</CYCLE><WIDTH>0.65</WIDTH><SHAPE>sine</SHAPE><OUT>I:_V5_</OUT></UseTemplate><UseTemplate Name="PULSE"><CYCLE>1.30</CYCLE><WIDTH>0.65</WIDTH><SHIFT>0.65</SHIFT><SHAPE>sine</SHAPE><OUT>I:_V6_</OUT></UseTemplate><UseTemplate Name="GLOW_LEVELS"><NODE>lamp_L</NODE><LAST>2</LAST><MUL>(I:_V5_) 40.0 *</MUL></UseTemplate><UseTemplate Name="GLOW_LEVELS"><NODE>lamp_R</NODE><LAST>2</LAST><MUL>(I:_V6_) 40.0 *</MUL></UseTemplate><UseTemplate Name="CLIP"><CLIP_NAME>anim_light</CLIP_NAME><BLEND>0.5 (I:_V5_) 0.5 * - (I:_V6_) 0.5 * +</BLEND></UseTemplate></Component></Behaviors></ModelInfo>"#;

    /// The fixture pair on disk: `<tmp>/model/` (the model XML's folder) and
    /// `<tmp>/lib/signals.xml`.
    pub(crate) fn pair() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("model")).unwrap();
        fs::create_dir_all(dir.path().join("lib")).unwrap();
        // The library with a byte order mark, as real ones often have.
        fs::write(
            dir.path().join("lib").join("signals.xml"),
            format!("\u{feff}{LIB}"),
        )
        .unwrap();
        let home = dir.path().join("model");
        (dir, home)
    }

    /// A model XML with its own inline templates, no includes.
    fn inline(body: &str) -> String {
        format!("<ModelInfo><Behaviors>{body}</Behaviors></ModelInfo>")
    }

    fn run(body: &str) -> Result<Vec<Primitive>, String> {
        primitives(&inline(body), None)
    }

    fn param<'a>(p: &'a Primitive, k: &str) -> &'a str {
        p.params.get(k).map(String::as_str).unwrap_or("<missing>")
    }

    #[test]
    fn fixture_pair_gives_the_expected_primitives_in_order() {
        let (_dir, home) = pair();
        let prims = primitives(MODEL, Some(&home)).unwrap();
        let kinds: Vec<_> = prims.iter().map(|p| p.kind).collect();
        use PrimitiveKind::*;
        assert_eq!(
            kinds,
            [
                Update,
                Update,
                EmissiveCode,
                EmissiveCode,
                EmissiveCode,
                EmissiveCode,
                EmissiveCode,
                EmissiveCode,
                AnimCode
            ]
        );
        assert_eq!(
            param(&prims[0], "UPDATE_CODE"),
            "(E:SIMULATION TIME, seconds) 0.0 + 0.65 1 * 1.30 max % sp0 l0 1 0.65 * <= if{ l0 2 * pi * 1.0 0.65 / * cos -0.5 * 0.5 + 1.0 0.0 - * 0.0 + (>I:_V5_) } els{ 0.0 (>I:_V5_) }"
        );
        assert_eq!(
            param(&prims[1], "UPDATE_CODE"),
            "(E:SIMULATION TIME, seconds) 0.65 + 0.65 1 * 1.30 max % sp0 l0 1 0.65 * <= if{ l0 2 * pi * 1.0 0.65 / * cos -0.5 * 0.5 + 1.0 0.0 - * 0.0 + (>I:_V6_) } els{ 0.0 (>I:_V6_) }"
        );
        assert_eq!(param(&prims[0], "FREQUENCY"), "30");
        for (i, n) in ["x0_lamp_L", "x1_lamp_L", "x2_lamp_L"].iter().enumerate() {
            let p = &prims[2 + i];
            assert_eq!(p.node.as_deref(), Some(*n));
            assert_eq!(param(p, "EMISSIVE_CODE"), "1 (I:_V5_) 40.0 * *");
        }
        for (i, n) in ["x0_lamp_R", "x1_lamp_R", "x2_lamp_R"].iter().enumerate() {
            let p = &prims[5 + i];
            assert_eq!(p.node.as_deref(), Some(*n));
            assert_eq!(param(p, "EMISSIVE_CODE"), "1 (I:_V6_) 40.0 * *");
        }
        let a = &prims[8];
        assert_eq!(param(a, "ANIM_NAME"), "anim_light");
        assert_eq!(
            param(a, "ANIM_CODE"),
            "1 if{ 0.0 1.0 min sp1 0.0 1.0 max sp2 0.5 (I:_V5_) 0.5 * - (I:_V6_) 0.5 * + l1 max l2 min sp3 l3 l1 - l2 l1 - / 100 0 - * 0 + } els{ 0 }"
        );
        assert_eq!(a.node, None);
    }

    #[test]
    fn default_does_not_override_a_callers_value_but_override_does() {
        let body = r#"
<Template Name="T"><Parameters Type="Default"><A>dflt</A></Parameters><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>#A#</UPDATE_CODE></UseTemplate></Template>
<Template Name="O"><Parameters Type="Override"><A>forced</A></Parameters><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>#A#</UPDATE_CODE></UseTemplate></Template>
<UseTemplate Name="T"><A>given</A></UseTemplate>
<UseTemplate Name="T" />
<UseTemplate Name="O"><A>given</A></UseTemplate>"#;
        let p = run(body).unwrap();
        let codes: Vec<_> = p.iter().map(|p| param(p, "UPDATE_CODE")).collect();
        assert_eq!(codes, ["given", "dflt", "forced"]);
    }

    #[test]
    fn case_with_check_alone_tests_set_and_not_empty() {
        let body = r#"
<Template Name="T"><Parameters Type="Default"><X /></Parameters><Switch><Case Check="X"><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>set</UPDATE_CODE></UseTemplate></Case><Default><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>unset</UPDATE_CODE></UseTemplate></Default></Switch></Template>
<UseTemplate Name="T"><X>v</X></UseTemplate>
<UseTemplate Name="T" />"#;
        let p = run(body).unwrap();
        let codes: Vec<_> = p.iter().map(|p| param(p, "UPDATE_CODE")).collect();
        assert_eq!(codes, ["set", "unset"]);
    }

    #[test]
    fn condition_false_branch_and_check_match() {
        let body = r#"
<Template Name="T"><Parameters Type="Default"><M /></Parameters>
<Condition Check="M" Match="yes"><True><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>T</UPDATE_CODE></UseTemplate></True><False><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>F</UPDATE_CODE></UseTemplate></False></Condition></Template>
<UseTemplate Name="T"><M>yes</M></UseTemplate>
<UseTemplate Name="T"><M>no</M></UseTemplate>
<UseTemplate Name="T" />"#;
        let p = run(body).unwrap();
        let codes: Vec<_> = p.iter().map(|p| param(p, "UPDATE_CODE")).collect();
        assert_eq!(codes, ["T", "F", "F"]);
    }

    #[test]
    fn loop_with_inc_two_and_inclusive_to() {
        let body = r#"<Loop><Setup><Param>I</Param><From>1</From><To>7</To><Inc>2</Inc></Setup><Do><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>#I#</UPDATE_CODE></UseTemplate></Do></Loop>"#;
        let p = run(body).unwrap();
        let codes: Vec<_> = p.iter().map(|p| param(p, "UPDATE_CODE")).collect();
        assert_eq!(codes, ["1", "3", "5", "7"]);
    }

    #[test]
    fn macro_inside_a_macro() {
        let (_dir, home) = pair();
        let xml = r#"<ModelInfo><Behaviors><Include RelativeFile="..\lib\signals.xml" /><UseTemplate Name="INIT"><TARGET>I:x</TARGET></UseTemplate></Behaviors></ModelInfo>"#;
        let p = primitives(xml, Some(&home)).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(param(&p[0], "UPDATE_CODE"), "1 1 + 1 + (>I:x)");
        assert_eq!(param(&p[0], "UPDATE_ONCE"), "1");
    }

    #[test]
    fn component_without_node_keeps_the_enclosing_node() {
        let body = r#"<Component ID="a" Node="outer"><Component ID="b"><UseTemplate Name="ASOBO_GT_Visibility_Code"><VISIBILITY_CODE>1</VISIBILITY_CODE></UseTemplate></Component><Component ID="c" Node="inner"><UseTemplate Name="ASOBO_GT_Visibility_Code"><VISIBILITY_CODE>0</VISIBILITY_CODE></UseTemplate></Component></Component>"#;
        let p = run(body).unwrap();
        assert_eq!(p[0].node.as_deref(), Some("outer"));
        assert_eq!(p[1].node.as_deref(), Some("inner"));
    }

    #[test]
    fn emissive_without_a_node_errs() {
        let body = r#"<UseTemplate Name="ASOBO_GT_Material_Emissive_Code"><EMISSIVE_CODE>1</EMISSIVE_CODE></UseTemplate>"#;
        let e = run(body).unwrap_err();
        assert!(e.contains("node"), "{e}");
        let body = r#"<UseTemplate Name="ASOBO_GT_Visibility_Code"><VISIBILITY_CODE>1</VISIBILITY_CODE></UseTemplate>"#;
        assert!(run(body).is_err());
    }

    #[test]
    fn a_parameter_set_in_one_sibling_call_is_unset_in_the_next() {
        let body = r#"
<Template Name="T"><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>[#A#]</UPDATE_CODE></UseTemplate></Template>
<UseTemplate Name="T"><A>one</A></UseTemplate>
<UseTemplate Name="T" />"#;
        let p = run(body).unwrap();
        assert_eq!(param(&p[0], "UPDATE_CODE"), "[one]");
        // An unset #A# is left as it is.
        assert_eq!(param(&p[1], "UPDATE_CODE"), "[#A#]");
    }

    #[test]
    fn call_arguments_are_substituted_in_the_callers_scope() {
        // The callee's own parameter of the same name must read the caller's value.
        let body = r#"
<Template Name="T"><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>#N#</UPDATE_CODE></UseTemplate></Template>
<Template Name="W"><Parameters Type="Default"><N>0</N></Parameters><UseTemplate Name="T"><N>x#N#</N></UseTemplate></Template>
<UseTemplate Name="W"><N>7</N></UseTemplate>"#;
        let p = run(body).unwrap();
        assert_eq!(param(&p[0], "UPDATE_CODE"), "x7");
    }

    #[test]
    fn unknown_templates_are_ignored() {
        let body = r#"<UseTemplate Name="ASOBO_GT_FX"><FX_GUID>1</FX_GUID></UseTemplate><UseTemplate Name="Nope" />"#;
        assert_eq!(run(body).unwrap(), vec![]);
    }

    #[test]
    fn a_missing_include_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let xml = r#"<ModelInfo><Behaviors><Include RelativeFile="gone.xml" /><Include ModelBehaviorFile="Asobo\Generic.xml" /><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>1</UPDATE_CODE></UseTemplate></Behaviors></ModelInfo>"#;
        let p = primitives(xml, Some(dir.path())).unwrap();
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn a_self_calling_template_hits_the_depth_limit() {
        let body = r#"<Template Name="R"><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>1</UPDATE_CODE></UseTemplate><UseTemplate Name="R" /></Template><UseTemplate Name="R" />"#;
        let e = run(body).unwrap_err();
        assert!(e.contains("depth"), "{e}");
    }

    #[test]
    fn the_iteration_limit_errs() {
        let body = r#"<Loop><Setup><Param>I</Param><From>0</From><To>20000</To><Inc>1</Inc></Setup><Do><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>1</UPDATE_CODE></UseTemplate></Do></Loop>"#;
        let e = run(body).unwrap_err();
        assert!(e.contains("iteration"), "{e}");
    }

    #[test]
    fn two_root_elements_still_yield_their_primitives() {
        let xml = r#"<Extra/><ModelInfo><Behaviors><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>1</UPDATE_CODE></UseTemplate></Behaviors></ModelInfo><Tail/>"#;
        assert!(roxmltree::Document::parse(xml).is_err());
        let p = primitives(xml, None).unwrap();
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn xml_without_behaviors_is_empty_and_not_parsed() {
        // Not well-formed on purpose: the text check comes first.
        assert_eq!(primitives("<ModelInfo><LODS>", None).unwrap(), vec![]);
    }

    #[test]
    fn model_xml_without_key_words_still_runs_when_the_include_has_them() {
        let (_dir, home) = pair();
        assert!(!MODEL.contains("ASOBO_GT_"));
        assert!(!MODEL.to_ascii_uppercase().contains("SIMULATION TIME"));
        assert_eq!(primitives(MODEL, Some(&home)).unwrap().len(), 9);
        // Without the include the key words are nowhere: nothing to read.
        assert_eq!(primitives(MODEL, None).unwrap(), vec![]);
    }

    /// The real pack, read-only; skipped when absent.
    #[test]
    #[ignore]
    fn real_arlanda_runway_guard() {
        // The runway-guard `model` folder of the Arlanda pack, named by the
        // environment variable MSFS2XP_GUARD_MODEL_DIR; skipped when unset.
        let Some(dir) = std::env::var_os("MSFS2XP_GUARD_MODEL_DIR") else {
            return;
        };
        let home = Path::new(&dir);
        let Ok(xml) = fs::read_to_string(home.join("runway_guard.xml")) else {
            return;
        };
        let p = primitives(&xml, Some(home)).unwrap();
        let count = |k| p.iter().filter(|p| p.kind == k).count();
        assert_eq!(count(PrimitiveKind::Update), 2);
        assert_eq!(count(PrimitiveKind::EmissiveCode), 6);
        assert_eq!(count(PrimitiveKind::AnimCode), 1);
        assert_eq!(
            param(&p[0], "UPDATE_CODE"),
            "(E:SIMULATION TIME, seconds) 0.0 + 0.65 1 * 1.30 max % sp0 l0 1 0.65 * <= if{ l0 2 * pi * 1.0 0.65 / * cos -0.5 * 0.5 + 1.0 0.0 - * 0.0 + (>I:_V5_) } els{ 0.0 (>I:_V5_) }"
        );
        assert_eq!(param(&p[2], "EMISSIVE_CODE"), "1 (I:_V5_) 40.0 * *");
    }
}

#[cfg(test)]
mod clock_tests {
    use super::tests::{pair, MODEL};
    use super::*;

    fn emissive_xml(nodes: &[(&str, &str)]) -> String {
        let mut s = String::from("<ModelInfo><Behaviors>");
        for (node, code) in nodes {
            s.push_str(&format!(
                "<Component ID=\"c\" Node=\"{node}\"><UseTemplate Name=\"ASOBO_GT_Material_Emissive_Code\"><EMISSIVE_CODE>{code}</EMISSIVE_CODE></UseTemplate></Component>"
            ));
        }
        s.push_str("</Behaviors></ModelInfo>");
        s
    }

    fn near(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn fixture_pair_period_windows_and_frames() {
        let (_dir, home) = pair();
        let t0 = std::time::Instant::now();
        let d = clock_drives(MODEL, Some(&home)).unwrap().unwrap();
        assert!(t0.elapsed().as_secs_f64() < 2.0, "{:?}", t0.elapsed());
        assert!(near(d.period_s, 1.3, 1e-6));
        assert!(near(d.step_s, 1.0 / 120.0, 1e-9));
        assert_eq!(d.hides.len(), 6);
        let names: Vec<_> = d.hides.iter().map(|h| h.node.as_str()).collect();
        assert_eq!(
            names,
            [
                "x0_lamp_L", "x1_lamp_L", "x2_lamp_L", "x0_lamp_R", "x1_lamp_R", "x2_lamp_R"
            ]
        );
        for (i, h) in d.hides.iter().enumerate() {
            assert_eq!(h.kind, HideKind::Emissive);
            let want: [(f32, f32); 2] = if i < 3 {
                [(0.0, 0.033), (0.617, 1.3)]
            } else {
                [(0.0, 0.683), (1.267, 1.3)]
            };
            assert_eq!(h.hidden.len(), 2, "{h:?}");
            for (g, w) in h.hidden.iter().zip(want) {
                assert!(near(g.0, w.0, 1e-6) && near(g.1, w.1, 1e-6), "{h:?}");
            }
        }
        assert_eq!(d.anims.len(), 1);
        let a = &d.anims[0];
        assert_eq!(a.clip, "anim_light");
        assert_eq!(a.frames.len(), 157);
        assert!(near(a.frames[0], 0.5, 1e-6));
        assert!(near(a.frames[39], 0.0, 1e-6));
        assert!(near(a.frames[78], 0.5, 1e-6));
        assert!(near(a.frames[117], 1.0, 1e-6));
        assert_eq!(a.frames[156], a.frames[0]);
        assert!(a.frames.iter().all(|f| (0.0..=1.0).contains(f)));
    }

    #[test]
    fn a_step_emissive_gives_240_steps() {
        let x = emissive_xml(&[("lens", "(E:SIMULATION TIME, seconds) 2 % 1 &lt;")]);
        let d = clock_drives(&x, None).unwrap().unwrap();
        assert!(near(d.period_s, 2.0, 1e-6));
        assert_eq!(d.hides.len(), 1);
        assert_eq!(d.hides[0].hidden.len(), 1);
        let w = d.hides[0].hidden[0];
        assert!(near(w.0, 1.0, 1e-6) && near(w.1, 2.0, 1e-6), "{w:?}");
    }

    #[test]
    fn constant_emissives_are_dropped_with_notes() {
        let x = emissive_xml(&[
            ("a", "1"),
            ("b", "0.5"),
            ("c", "(E:SIMULATION TIME, seconds) 2 % 1 &lt;"),
        ]);
        let d = clock_drives(&x, None).unwrap().unwrap();
        assert_eq!(d.hides.len(), 1);
        assert_eq!(d.hides[0].node, "c");
        assert_eq!(d.notes.len(), 2, "{:?}", d.notes);
    }

    #[test]
    fn only_constant_drives_err() {
        let x = emissive_xml(&[("a", "1"), ("b", "0.5")]);
        let e = clock_drives(&x, None).unwrap_err();
        assert!(e.contains("every drive is constant"), "{e}");
    }

    #[test]
    fn a_constant_visibility_zero_is_never_shown() {
        let x = "<ModelInfo><Behaviors><Component ID=\"c\" Node=\"gone\"><UseTemplate Name=\"ASOBO_GT_Visibility_Code\"><VISIBILITY_CODE>0</VISIBILITY_CODE></UseTemplate></Component><Component ID=\"d\" Node=\"blink\"><UseTemplate Name=\"ASOBO_GT_Visibility_Code\"><VISIBILITY_CODE>(E:SIMULATION TIME, seconds) 1 % 0.5 &lt;</VISIBILITY_CODE></UseTemplate></Component></Behaviors></ModelInfo>";
        let d = clock_drives(x, None).unwrap().unwrap();
        assert!(near(d.period_s, 1.0, 1e-6));
        assert_eq!(d.hides.len(), 2);
        assert_eq!(d.hides[0].node, "gone");
        assert_eq!(d.hides[0].kind, HideKind::Visibility);
        assert_eq!(d.hides[0].hidden, vec![(0.0, d.period_s)]);
        let w = &d.hides[1].hidden;
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(near(w[0].0, 0.5, 1e-6) && near(w[0].1, 1.0, 1e-6), "{w:?}");
    }

    #[test]
    fn an_accumulator_has_no_period() {
        let x = "<ModelInfo><Behaviors><UseTemplate Name=\"ASOBO_GT_Update\"><UPDATE_CODE>(I:n) 1 + (&gt;I:n)</UPDATE_CODE></UseTemplate><Component ID=\"c\" Node=\"lens\"><UseTemplate Name=\"ASOBO_GT_Material_Emissive_Code\"><EMISSIVE_CODE>(I:n)</EMISSIVE_CODE></UseTemplate></Component></Behaviors></ModelInfo>";
        let e = clock_drives(x, None).unwrap_err();
        assert!(
            e.contains("no period that is a whole multiple of 1/120 s within 30 s"),
            "{e}"
        );
    }

    #[test]
    fn an_a_variable_read_errs_naming_it() {
        let x = emissive_xml(&[("lens", "(A:TITLE, string)")]);
        let e = clock_drives(&x, None).unwrap_err();
        assert!(e.contains("A:TITLE"), "{e}");
    }

    #[test]
    fn no_clocked_primitive_gives_none() {
        let x = "<ModelInfo><Behaviors></Behaviors></ModelInfo>";
        assert_eq!(clock_drives(x, None), Ok(None));
        assert_eq!(clock_drives("<ModelInfo/>", None), Ok(None));
    }

    #[test]
    fn a_constant_animation_is_dropped_with_a_note() {
        let x = "<ModelInfo><Behaviors><UseTemplate Name=\"ASOBO_GT_Anim_Code\"><ANIM_NAME>c</ANIM_NAME><ANIM_CODE>50</ANIM_CODE></UseTemplate><Component ID=\"c\" Node=\"lens\"><UseTemplate Name=\"ASOBO_GT_Material_Emissive_Code\"><EMISSIVE_CODE>(E:SIMULATION TIME, seconds) 2 % 1 &lt;</EMISSIVE_CODE></UseTemplate></Component></Behaviors></ModelInfo>";
        let d = clock_drives(x, None).unwrap().unwrap();
        assert!(d.anims.is_empty());
        assert_eq!(d.notes.len(), 1);
    }
}

#[cfg(test)]
mod eval_tests {
    use super::*;

    const V5: &str = "(E:SIMULATION TIME, seconds) 0.0 + 0.65 1 * 1.30 max % sp0 l0 1 0.65 * <= if{ l0 2 * pi * 1.0 0.65 / * cos -0.5 * 0.5 + 1.0 0.0 - * 0.0 + (>I:_V5_) } els{ 0.0 (>I:_V5_) }";
    const ANIM: &str = "1 if{ 0.0 1.0 min sp1 0.0 1.0 max sp2 0.5 (I:_V5_) 0.5 * - (I:_V6_) 0.5 * + l1 max l2 min sp3 l3 l1 - l2 l1 - / 100 0 - * 0 + } els{ 0 }";

    fn ev(code: &str) -> f64 {
        Machine::new().run(code, 0.0).unwrap()
    }

    #[test]
    fn arithmetic_operators() {
        assert_eq!(ev("7 2 +"), 9.0);
        assert_eq!(ev("7 2 -"), 5.0);
        assert_eq!(ev("7 2 *"), 14.0);
        assert_eq!(ev("7 2 /"), 3.5);
        assert_eq!(ev("7 2 min"), 2.0);
        assert_eq!(ev("7 2 max"), 7.0);
        assert_eq!(ev("-0.5 2 *"), -1.0);
        assert_eq!(ev("3 4 -"), -1.0);
        assert_eq!(ev("2 neg abs"), 2.0);
        assert_eq!(ev("9 sqrt"), 3.0);
        assert!((ev("pi cos") + 1.0).abs() < 1e-12);
        assert!(ev("0 sin").abs() < 1e-12);
        assert!(ev("0 tan").abs() < 1e-12);
        assert!(ev("1 acos").abs() < 1e-12);
        assert!(ev("0 asin").abs() < 1e-12);
        assert!(ev("0 atan").abs() < 1e-12);
        assert_eq!(ev("2.6 near"), 3.0);
        assert_eq!(ev("2.6 flr"), 2.0);
        assert_eq!(ev("2.1 ceil"), 3.0);
        assert_eq!(ev("-2.7 int"), -2.0);
    }

    #[test]
    fn comparison_and_logic_operators() {
        assert_eq!(ev("1 2 <"), 1.0);
        assert_eq!(ev("2 2 <"), 0.0);
        assert_eq!(ev("2 2 <="), 1.0);
        assert_eq!(ev("3 2 >"), 1.0);
        assert_eq!(ev("2 3 >="), 0.0);
        assert_eq!(ev("2 2 =="), 1.0);
        assert_eq!(ev("2 2 !="), 0.0);
        assert_eq!(ev("1 0 and"), 0.0);
        assert_eq!(ev("1 5 and"), 1.0);
        assert_eq!(ev("0 5 or"), 1.0);
        assert_eq!(ev("0 0 or"), 0.0);
        assert_eq!(ev("0 !"), 1.0);
        assert_eq!(ev("3 !"), 0.0);
        assert_eq!(ev("6 3 &"), 2.0);
        assert_eq!(ev("6 3 |"), 7.0);
    }

    #[test]
    fn remainder_and_zero_divisors() {
        assert!((ev("1.30 1.30 %")).abs() < 1e-12);
        assert!((ev("1.5 1.30 %") - 0.2).abs() < 1e-12);
        assert_eq!(ev("-7 3 %"), -1.0);
        assert_eq!(ev("7 -3 %"), 1.0);
        assert_eq!(ev("7 0 %"), 0.0);
        assert_eq!(ev("7 0 /"), 0.0);
    }

    #[test]
    fn registers_and_stack() {
        assert_eq!(ev("5 sp0 l0 l0 +"), 10.0);
        assert_eq!(ev("5 s1 l1 +"), 10.0);
        assert_eq!(ev("5 sp0 6 sp0 l0"), 6.0);
        assert_eq!(ev("l7"), 0.0);
        assert_eq!(ev(""), 0.0);
        assert_eq!(ev("+"), 0.0);
        assert_eq!(ev("3 +"), 3.0);
        // registers reset at each run
        let mut m = Machine::new();
        assert_eq!(m.run("9 sp4", 0.0).unwrap(), 0.0);
        assert_eq!(m.run("l4", 0.0).unwrap(), 0.0);
    }

    #[test]
    fn if_blocks() {
        assert_eq!(ev("1 if{ 10 } els{ 20 }"), 10.0);
        assert_eq!(ev("0 if{ 10 } els{ 20 }"), 20.0);
        assert_eq!(ev("1 if{ 10 }"), 10.0);
        assert_eq!(ev("5 0 if{ 10 }"), 5.0);
        assert_eq!(ev("1 if{ 0 if{ 1 } els{ 2 } } els{ 3 }"), 2.0);
        assert_eq!(ev("0 if{ 1 } els{ 1 if{ 7 } els{ 8 } }"), 7.0);
        assert!(check("1 if{ 2 ").is_err());
        assert!(check("2 }").is_err());
        assert!(check("els{ 1 }").is_err());
    }

    #[test]
    fn locals_persist_and_registers_do_not() {
        let mut m = Machine::new();
        assert_eq!(m.run("4 (>I:x)", 0.0).unwrap(), 0.0);
        assert_eq!(m.run("(I:x) 1 +", 0.0).unwrap(), 5.0);
        assert_eq!(m.run("(I:unset)", 0.0).unwrap(), 0.0);
        m.run("2 (>L:y) 3 (>O:z)", 0.0).unwrap();
        assert_eq!(m.run("(L:y) (O:z) +", 0.0).unwrap(), 5.0);
        // a clone carries the locals
        let mut c = m.clone();
        assert_eq!(c.run("(I:x)", 0.0).unwrap(), 4.0);
    }

    #[test]
    fn simulation_time_variable() {
        let mut m = Machine::new();
        assert_eq!(m.run("(E:SIMULATION TIME, seconds)", 2.5).unwrap(), 2.5);
        assert_eq!(m.run("(E:simulation time,seconds)", 3.5).unwrap(), 3.5);
        assert_eq!(m.run("(E:Simulation Time, minutes) 2 *", 1.0).unwrap(), 2.0);
    }

    #[test]
    fn v5_update_code_over_one_cycle() {
        let mut m = Machine::new();
        let at = |m: &mut Machine, t: f64| {
            m.run(V5, t).unwrap();
            m.run("(I:_V5_)", t).unwrap()
        };
        assert!(at(&mut m, 0.0).abs() < 1e-9);
        assert!((at(&mut m, 0.325) - 1.0).abs() < 1e-9);
        assert!(at(&mut m, 0.65).abs() < 1e-9);
        assert!(at(&mut m, 0.975).abs() < 1e-9);
        assert!((at(&mut m, 1.30 + 0.325) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn anim_code_maps_to_a_frame() {
        let run = |v5: f64, v6: f64| {
            let mut m = Machine::new();
            m.run(&format!("{v5} (>I:_V5_) {v6} (>I:_V6_)"), 0.0).unwrap();
            m.run(ANIM, 0.0).unwrap()
        };
        assert!((run(0.0, 0.0) - 50.0).abs() < 1e-9);
        assert!(run(1.0, 0.0).abs() < 1e-9);
        assert!((run(1.0, 1.0) - 50.0).abs() < 1e-9);
        assert!((run(0.0, 1.0) - 100.0).abs() < 1e-9);
    }

    #[test]
    fn check_accepts_known_and_rejects_the_rest() {
        assert!(check(V5).is_ok());
        assert!(check(ANIM).is_ok());
        assert!(check("(L:x) (>L:y)").is_ok());
        assert!(check("0 if{ 1 } els{ (A:TITLE, string) }")
            .unwrap_err()
            .0
            .contains("A:TITLE"));
        assert!(check("(Z:Mode)").is_err());
        assert!(check("(K:TOGGLE)").is_err());
        assert!(check("(E:LOCAL TIME, seconds)").is_err());
        assert!(check("(>E:SIMULATION TIME, seconds)").is_err());
        assert!(check("rand").unwrap_err().0.contains("rand"));
        assert!(check("seed").is_err());
        assert!(check("'text'").is_err());
        assert!(check("\"two words\"").is_err());
        assert!(check("1 frobnicate +").unwrap_err().0.contains("frobnicate"));
        assert!(check("sp50").is_err());
        assert!(check("inf").is_err());
        assert!(check("nan").is_err());
    }
}
