//! HLSL to GLSL, for the pixel shaders people have for Windows Terminal.
//!
//! HLSL converts between types by itself where GLSL refuses to, so this keeps track of the type of
//! every expression and writes the conversions out. It goes through the file once: in HLSL too,
//! everything has to be declared before it is used.
//!
//! Matrices are stored transposed, because `m[0]` is a row in HLSL and a column in GLSL.

use std::collections::HashMap;
use std::fmt::Write;

pub struct Translated {
    pub glsl: String,
    /// Whether it uses `Time`, so that it has to be drawn all the time.
    pub animated: bool,
}

type Res<T> = Result<T, String>;

// ---- Preprocessor ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Ident,
    Number,
    Punct,
    Text,
}

#[derive(Clone, Debug)]
struct Tok {
    kind: Kind,
    text: String,
    line: usize,
    /// Straight after the token before it, which is how `#define F(x)` differs from `#define F (x)`.
    tight: bool,
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (c, it.peek()) {
            ('/', Some('/')) => {
                while it.peek().is_some_and(|c| *c != '\n') {
                    it.next();
                }
            }
            ('/', Some('*')) => {
                it.next();
                out.push(' ');
                let mut last = ' ';
                for c in it.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                    }
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

const PUNCT: [&str; 21] =
    ["<<=", ">>=", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "::"];

fn tokens(s: &str, line: usize) -> Res<Vec<Tok>> {
    let c: Vec<char> = s.chars().collect();
    let (mut i, mut out, mut tight) = (0, vec![], false);
    while i < c.len() {
        let start = i;
        if c[i].is_whitespace() {
            i += 1;
            tight = false;
            continue;
        }
        let kind = if c[i].is_ascii_alphabetic() || c[i] == '_' {
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            Kind::Ident
        } else if c[i].is_ascii_digit() || c[i] == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit) {
            let hex = c[i] == '0' && matches!(c.get(i + 1), Some('x' | 'X'));
            while i < c.len()
                && (c[i].is_ascii_alphanumeric() || c[i] == '.' || !hex && matches!(c[i], '+' | '-') && matches!(c[i - 1], 'e' | 'E'))
            {
                i += 1;
            }
            Kind::Number
        } else if c[i] == '"' {
            i += 1;
            while i < c.len() && c[i] != '"' {
                i += 1;
            }
            i = (i + 1).min(c.len());
            Kind::Text
        } else if c[i].is_ascii() {
            let n = PUNCT.iter().find(|p| p.chars().eq(c[i..].iter().take(p.len()).copied())).map_or(1, |p| p.len());
            i += n;
            Kind::Punct
        } else {
            return Err(format!("line {line}: unexpected character {:?}", c[i]));
        };
        out.push(Tok { kind, text: c[start..i].iter().collect(), line, tight });
        tight = true;
    }
    Ok(out)
}

#[derive(Clone)]
struct Macro {
    params: Option<Vec<String>>,
    body: Vec<Tok>,
}

struct Pre<'a> {
    macros: HashMap<String, Macro>,
    include: &'a dyn Fn(&str) -> Option<String>,
    out: Vec<Tok>,
}

const TOO_BIG: usize = 400_000;

impl Pre<'_> {
    fn file(&mut self, text: &str, depth: usize) -> Res<()> {
        if depth > 16 {
            return Err("files include each other without end".into());
        }
        // Whether this part counts, and whether an earlier branch of the same #if did
        let mut ifs: Vec<(bool, bool)> = vec![];
        let text = strip_comments(&text.replace("\r\n", "\n"));
        let mut lines = text.lines().enumerate();
        let mut pending: Vec<Tok> = vec![];
        while let Some((n, first)) = lines.next() {
            let mut l = first.to_string();
            while l.ends_with('\\') {
                l.pop();
                match lines.next() {
                    Some((_, next)) => l.push_str(next),
                    None => break,
                }
            }
            let n = n + 1;
            let on = ifs.iter().all(|i| i.0);
            let Some(d) = l.trim_start().strip_prefix('#') else {
                if on {
                    pending.extend(tokens(&l, n)?);
                }
                continue;
            };
            // Macros mean what they did up to here
            let done = std::mem::take(&mut pending);
            self.expand(done, &mut vec![])?;
            let d = d.trim_start();
            let (word, rest) = d.split_at(d.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(d.len()));
            let rest = rest.trim();
            let known = |s: &Self| s.macros.contains_key(rest);
            match word {
                "if" => ifs.push(if on && self.condition(rest, n)? { (true, true) } else { (false, false) }),
                "ifdef" => ifs.push((known(self), known(self))),
                "ifndef" => ifs.push((!known(self), !known(self))),
                "else" | "elif" => {
                    let (_, taken) = ifs.pop().ok_or_else(|| format!("line {n}: #{word} without #if"))?;
                    let here = !taken && ifs.iter().all(|i| i.0) && (word == "else" || self.condition(rest, n)?);
                    ifs.push((here, taken || here));
                }
                "endif" => {
                    ifs.pop().ok_or_else(|| format!("line {n}: #endif without #if"))?;
                }
                _ if !on => {}
                "define" => {
                    let t = tokens(rest, n)?;
                    let name = t.first().filter(|t| t.kind == Kind::Ident).ok_or_else(|| format!("line {n}: #define needs a name"))?;
                    let mut body = 1;
                    let params = t.get(1).filter(|t| t.text == "(" && t.tight).map(|_| {
                        let end = t.iter().position(|t| t.text == ")").unwrap_or(t.len());
                        body = (end + 1).min(t.len());
                        t[2.min(end)..end].iter().filter(|t| t.kind == Kind::Ident).map(|t| t.text.clone()).collect()
                    });
                    self.macros.insert(name.text.clone(), Macro { params, body: t[body..].to_vec() });
                }
                "undef" => {
                    self.macros.remove(rest);
                }
                "include" => {
                    let name = rest.trim_matches(['"', '<', '>', ' ']);
                    let text = (self.include)(name).ok_or_else(|| format!("line {n}: could not read {name}"))?;
                    self.file(&text, depth + 1)?;
                }
                "error" => return Err(format!("line {n}: {rest}")),
                "pragma" | "line" | "" => {}
                _ => return Err(format!("line {n}: #{word} isn't supported")),
            }
        }
        self.expand(pending, &mut vec![])
    }

    /// Append tokens to the output, with macros replaced. `busy` has the ones being replaced already.
    fn expand(&mut self, toks: Vec<Tok>, busy: &mut Vec<String>) -> Res<()> {
        let mut i = 0;
        while i < toks.len() {
            let t = &toks[i];
            i += 1;
            if self.out.len() > TOO_BIG {
                return Err("the shader is too long".into());
            }
            let m = (t.kind == Kind::Ident && !busy.contains(&t.text)).then(|| self.macros.get(&t.text).cloned()).flatten();
            let Some(m) = m else {
                self.out.push(t.clone());
                continue;
            };
            let mut body = m.body;
            if let Some(params) = m.params {
                if toks.get(i).is_none_or(|t| t.text != "(") {
                    self.out.push(t.clone());
                    continue;
                }
                let (mut args, mut depth) = (vec![vec![]], 0);
                loop {
                    let a = toks.get(i).ok_or_else(|| format!("line {}: {} is missing a )", t.line, t.text))?;
                    i += 1;
                    match a.text.as_str() {
                        "(" | "[" if depth > 0 => depth += 1,
                        "(" => {
                            depth = 1;
                            continue;
                        }
                        ")" | "]" => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        "," if depth == 1 => {
                            args.push(vec![]);
                            continue;
                        }
                        _ => {}
                    }
                    args.last_mut().unwrap().push(a.clone());
                }
                if args.len() != params.len() && !(params.is_empty() && args[0].is_empty()) {
                    return Err(format!("line {}: {} takes {} arguments", t.line, t.text, params.len()));
                }
                // Arguments are expanded before they are put in
                let mut full = vec![];
                for a in args {
                    let before = std::mem::take(&mut self.out);
                    let r = self.expand(a, busy);
                    full.push(std::mem::replace(&mut self.out, before));
                    r?;
                }
                body = body
                    .into_iter()
                    .flat_map(|b| match params.iter().position(|p| *p == b.text) {
                        Some(p) => full[p].clone(),
                        None => vec![b],
                    })
                    .collect();
            }
            if body.len() > TOO_BIG {
                return Err("the shader is too long".into());
            }
            body.iter_mut().for_each(|b| b.line = t.line);
            busy.push(t.text.clone());
            let r = self.expand(body, busy);
            busy.pop();
            r?;
        }
        Ok(())
    }

    fn condition(&mut self, s: &str, line: usize) -> Res<bool> {
        let mut t = vec![];
        let mut it = tokens(s, line)?.into_iter().peekable();
        while let Some(k) = it.next() {
            if k.text != "defined" {
                t.push(k);
                continue;
            }
            let paren = it.next_if(|t| t.text == "(").is_some();
            let name = it.next().ok_or_else(|| format!("line {line}: defined needs a name"))?;
            if paren {
                it.next();
            }
            let text = if self.macros.contains_key(&name.text) { "1" } else { "0" };
            t.push(Tok { kind: Kind::Number, text: text.into(), ..name });
        }
        let before = std::mem::take(&mut self.out);
        let r = self.expand(t, &mut vec![]);
        let t = std::mem::replace(&mut self.out, before);
        r?;
        let mut at = 0;
        let v = number(&t, &mut at, 0).filter(|_| at == t.len());
        v.map(|v| v != 0).ok_or_else(|| format!("line {line}: can't make sense of #if {s}"))
    }
}

fn number(t: &[Tok], at: &mut usize, min: u8) -> Option<i64> {
    let k = t.get(*at)?;
    *at += 1;
    let mut a = match (k.kind, k.text.as_str()) {
        (Kind::Number, n) => int_value(n)?,
        // As in C, a name that isn't defined is zero
        (Kind::Ident, "true") => 1,
        (Kind::Ident, _) => 0,
        (_, "(") => {
            let v = number(t, at, 0)?;
            (t.get(*at)?.text == ")").then(|| *at += 1)?;
            v
        }
        (_, "!") => (number(t, at, 20)? == 0) as i64,
        (_, "-") => number(t, at, 20)?.wrapping_neg(),
        _ => return None,
    };
    while let Some(op) = t.get(*at).map(|t| t.text.as_str()) {
        let Some(p) = binary(op).filter(|p| *p >= min) else { break };
        *at += 1;
        let b = number(t, at, p + 1)?;
        a = fold(op, a, b)?;
    }
    Some(a)
}

fn int_value(n: &str) -> Option<i64> {
    let n = n.trim_end_matches(['u', 'U', 'l', 'L']);
    match n.strip_prefix("0x").or(n.strip_prefix("0X")) {
        Some(h) => i64::from_str_radix(h, 16).ok(),
        None => n.parse().ok(),
    }
}

fn fold(op: &str, a: i64, b: i64) -> Option<i64> {
    Some(match op {
        "+" => a.checked_add(b)?,
        "-" => a.checked_sub(b)?,
        "*" => a.checked_mul(b)?,
        "/" => a.checked_div(b)?,
        "%" => a.checked_rem(b)?,
        "==" => (a == b) as i64,
        "!=" => (a != b) as i64,
        "<" => (a < b) as i64,
        ">" => (a > b) as i64,
        "<=" => (a <= b) as i64,
        ">=" => (a >= b) as i64,
        "&&" => (a != 0 && b != 0) as i64,
        "||" => (a != 0 || b != 0) as i64,
        _ => return None,
    })
}

/// How tightly an operator binds.
fn binary(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        _ => return None,
    })
}

// ---- Types ----

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
enum Base {
    Bool,
    Int,
    Uint,
    Float,
}

#[derive(Clone, PartialEq, Debug)]
enum Ty {
    Void,
    /// A scalar has size 1.
    Vec(Base, usize),
    Mat(usize, usize),
    /// What sampling it gives.
    Texture(usize),
    Sampler,
    Struct(String),
    Array(Box<Ty>, usize),
}

const BOOL: Ty = Ty::Vec(Base::Bool, 1);
const INT: Ty = Ty::Vec(Base::Int, 1);
const FLOAT: Ty = Ty::Vec(Base::Float, 1);

impl Ty {
    fn named(s: &str) -> Option<Ty> {
        let split = s.find(|c: char| c.is_ascii_digit() && !s.starts_with("min")).unwrap_or(s.len());
        let (name, dims) = if s.starts_with("min") {
            let cut = ["min16float", "min10float", "min16int", "min12int", "min16uint"].iter().find(|p| s.starts_with(**p))?;
            s.split_at(cut.len())
        } else {
            s.split_at(split)
        };
        let base = match name {
            "bool" => Base::Bool,
            "int" | "min16int" | "min12int" => Base::Int,
            "uint" | "dword" | "min16uint" => Base::Uint,
            "float" | "half" | "double" | "min16float" | "min10float" => Base::Float,
            "void" if dims.is_empty() => return Some(Ty::Void),
            "vector" if dims.is_empty() => return Some(Ty::Vec(Base::Float, 4)),
            "matrix" if dims.is_empty() => return Some(Ty::Mat(4, 4)),
            "SamplerState" | "sampler" | "SamplerComparisonState" if dims.is_empty() => return Some(Ty::Sampler),
            _ if s == "Texture2D" => return Some(Ty::Texture(4)),
            _ => return None,
        };
        let n = |c: u8| (b'1'..=b'4').contains(&c).then(|| (c - b'0') as usize);
        match dims.as_bytes() {
            [] => Some(Ty::Vec(base, 1)),
            [a] => Some(Ty::Vec(base, n(*a)?)),
            [r, b'x', c] => match (n(*r)?, n(*c)?) {
                (1, c) => Some(Ty::Vec(base, c)),
                (r, 1) => Some(Ty::Vec(base, r)),
                (r, c) => (base == Base::Float).then_some(Ty::Mat(r, c)),
            },
            _ => None,
        }
    }

    fn glsl(&self) -> String {
        match self {
            Ty::Void => "void".into(),
            Ty::Vec(b, 1) => ["bool", "int", "uint", "float"][*b as usize].into(),
            Ty::Vec(b, n) => format!("{}vec{n}", ["b", "i", "u", ""][*b as usize]),
            Ty::Mat(r, c) => format!("mat{r}x{c}"),
            Ty::Texture(_) => "sampler2D".into(),
            Ty::Sampler => "int".into(),
            Ty::Struct(n) => ident(n),
            Ty::Array(t, n) => format!("{}[{n}]", t.glsl()),
        }
    }

    /// The name in HLSL, for messages.
    fn name(&self) -> String {
        match self {
            Ty::Vec(b, n) => {
                let b = ["bool", "int", "uint", "float"][*b as usize];
                if *n == 1 { b.into() } else { format!("{b}{n}") }
            }
            Ty::Mat(r, c) => format!("float{r}x{c}"),
            Ty::Texture(_) => "Texture2D".into(),
            Ty::Sampler => "SamplerState".into(),
            Ty::Struct(n) => n.clone(),
            Ty::Array(t, n) => format!("{}[{n}]", t.name()),
            Ty::Void => "void".into(),
        }
    }

    fn with(&self, b: Base) -> Ty {
        match self {
            Ty::Vec(_, n) => Ty::Vec(b, *n),
            t => t.clone(),
        }
    }
    fn base(&self) -> Base {
        if let Ty::Vec(b, _) = self { *b } else { Base::Float }
    }
    fn size(&self) -> usize {
        match self {
            Ty::Vec(_, n) => *n,
            Ty::Mat(r, c) => r * c,
            _ => 0,
        }
    }
}

/// A name that can't be one of GLSL's own, which has other keywords and functions.
fn ident(s: &str) -> String {
    format!("h{}", s.replace("__", "_u_u").replace("__", "_u"))
}

#[derive(Clone, Debug)]
struct Ex {
    s: String,
    ty: Ty,
    /// If it is known now, for the sizes of arrays.
    value: Option<i64>,
    lvalue: bool,
}

fn ex(s: impl Into<String>, ty: Ty) -> Ex {
    Ex { s: s.into(), ty, value: None, lvalue: false }
}

#[derive(Clone)]
struct Var {
    s: String,
    ty: Ty,
    value: Option<i64>,
    time: bool,
}

#[derive(Clone)]
struct Param {
    name: String,
    ty: Ty,
    /// `in`, `out` or `inout`.
    dir: &'static str,
    semantic: String,
    default: Option<String>,
}

struct Function {
    params: Vec<Param>,
    ret: Ty,
}

struct Struct {
    fields: Vec<(String, Ty, String)>,
}

/// The names HLSL has for functions that are the same in GLSL: all arguments and the result have the same type.
const SAME: &[(&str, &str, usize)] = &[
    ("acos", "acos", 1),
    ("asin", "asin", 1),
    ("atan", "atan", 1),
    ("ceil", "ceil", 1),
    ("cos", "cos", 1),
    ("cosh", "cosh", 1),
    ("degrees", "degrees", 1),
    ("exp", "exp", 1),
    ("exp2", "exp2", 1),
    ("floor", "floor", 1),
    ("frac", "fract", 1),
    ("fwidth", "fwidth", 1),
    ("log", "log", 1),
    ("log2", "log2", 1),
    ("log10", "zz_log10", 1),
    ("normalize", "normalize", 1),
    ("radians", "radians", 1),
    ("rcp", "1.0/", 1),
    ("round", "roundEven", 1),
    ("rsqrt", "inversesqrt", 1),
    ("saturate", "zz_saturate", 1),
    ("sin", "sin", 1),
    ("sinh", "sinh", 1),
    ("sqrt", "sqrt", 1),
    ("tan", "tan", 1),
    ("tanh", "tanh", 1),
    ("trunc", "trunc", 1),
    ("ddx", "dFdx", 1),
    ("ddx_coarse", "dFdx", 1),
    ("ddx_fine", "dFdx", 1),
    // The y axis points down in HLSL
    ("ddy", "-dFdy", 1),
    ("ddy_coarse", "-dFdy", 1),
    ("ddy_fine", "-dFdy", 1),
    ("atan2", "atan", 2),
    ("fmod", "zz_fmod", 2),
    ("pow", "pow", 2),
    ("reflect", "reflect", 2),
    ("step", "step", 2),
    ("faceforward", "faceforward", 3),
    ("lerp", "mix", 3),
    ("smoothstep", "smoothstep", 3),
];

const HELPERS: &str = "
#define FOR_ALL(M) M(float) M(vec2) M(vec3) M(vec4)
#define M(T) \\
T zz_fmod(T a, T b) { return a - b * trunc(a / b); } \\
T zz_saturate(T a) { return clamp(a, T(0.0), T(1.0)); } \\
T zz_log10(T a) { return log(a) / log(T(10.0)); }
FOR_ALL(M)
#undef M
bvec2 zz_and(bvec2 a, bvec2 b) { return bvec2(a.x && b.x, a.y && b.y); }
bvec3 zz_and(bvec3 a, bvec3 b) { return bvec3(a.x && b.x, a.y && b.y, a.z && b.z); }
bvec4 zz_and(bvec4 a, bvec4 b) { return bvec4(a.x && b.x, a.y && b.y, a.z && b.z, a.w && b.w); }
bvec2 zz_or(bvec2 a, bvec2 b) { return not(zz_and(not(a), not(b))); }
bvec3 zz_or(bvec3 a, bvec3 b) { return not(zz_and(not(a), not(b))); }
bvec4 zz_or(bvec4 a, bvec4 b) { return not(zz_and(not(a), not(b))); }
void zz_clip(float a) { if (a < 0.0) discard; }
void zz_clip(vec2 a) { if (any(lessThan(a, vec2(0.0)))) discard; }
void zz_clip(vec3 a) { if (any(lessThan(a, vec3(0.0)))) discard; }
void zz_clip(vec4 a) { if (any(lessThan(a, vec4(0.0)))) discard; }
vec4 zz_load(sampler2D t, ivec2 p, int l) {
    ivec2 s = textureSize(t, l);
    return any(lessThan(p, ivec2(0))) || any(greaterThanEqual(p, s)) ? vec4(0.0) : texelFetch(t, p, l);
}
";

/// The uniforms are `zz_cb` (what Windows Terminal passes in its constant buffer), `zz_tex0` (the text),
/// `zz_tex1` (the image) and `zz_rect` (left and top edge in GL's coordinates, width and height).
const HEADER: &str = "#version 330 core
uniform vec4 zz_cb[2];
uniform sampler2D zz_tex0;
uniform sampler2D zz_tex1;
uniform vec4 zz_rect;
out vec4 zz_out;
";

struct Parser {
    t: Vec<Tok>,
    at: usize,
    out: String,
    scopes: Vec<HashMap<String, Var>>,
    functions: HashMap<String, Vec<Function>>,
    structs: HashMap<String, Struct>,
    aliases: HashMap<String, Ty>,
    buffers: usize,
    textures: usize,
    ret: Ty,
    animated: bool,
    /// How deeply nested this is, because the stack is only so large.
    depth: usize,
}

const MODIFIERS: [&str; 15] = [
    "static",
    "const",
    "uniform",
    "extern",
    "inline",
    "precise",
    "row_major",
    "column_major",
    "nointerpolation",
    "linear",
    "centroid",
    "noperspective",
    "volatile",
    "unorm",
    "snorm",
];

/// Translate a pixel shader with an entry point named `main`.
pub fn translate(source: &str, include: &dyn Fn(&str) -> Option<String>) -> Res<Translated> {
    let mut pre = Pre { macros: HashMap::new(), include, out: vec![] };
    pre.file(source.trim_start_matches('\u{feff}'), 0)?;
    let mut p = Parser {
        t: pre.out,
        at: 0,
        out: format!("{HEADER}{HELPERS}"),
        scopes: vec![HashMap::new()],
        functions: HashMap::new(),
        structs: HashMap::new(),
        aliases: HashMap::new(),
        buffers: 0,
        textures: 0,
        ret: Ty::Void,
        animated: false,
        depth: 0,
    };
    let done = p.file().and_then(|()| p.entry());
    done.map_err(|e| match p.t.get(p.at.saturating_sub(1).min(p.t.len().saturating_sub(1))) {
        Some(t) => format!("line {}: {e}", t.line),
        None => e,
    })?;
    Ok(Translated { glsl: p.out, animated: p.animated })
}

impl Parser {
    // ---- Tokens ----

    fn peek(&self) -> &str {
        self.ahead(0)
    }
    fn ahead(&self, n: usize) -> &str {
        self.t.get(self.at + n).map_or("", |t| &t.text)
    }
    fn next(&mut self) -> Res<Tok> {
        let t = self.t.get(self.at).cloned().ok_or("the file ends too early")?;
        self.at += 1;
        Ok(t)
    }
    fn eat(&mut self, s: &str) -> bool {
        let is = self.t.get(self.at).is_some_and(|t| t.text == s && t.kind != Kind::Text);
        self.at += is as usize;
        is
    }
    fn expect(&mut self, s: &str) -> Res<()> {
        let got = self.next()?;
        if got.text == s { Ok(()) } else { Err(format!("expected {s} and found {}", got.text)) }
    }
    fn name(&mut self) -> Res<String> {
        let t = self.next()?;
        if t.kind == Kind::Ident { Ok(t.text) } else { Err(format!("expected a name and found {}", t.text)) }
    }

    /// Whether a type is next.
    fn type_ahead(&self) -> Option<Ty> {
        let s = self.t.get(self.at).filter(|t| t.kind == Kind::Ident)?.text.as_str();
        Ty::named(s).or_else(|| self.aliases.get(s).cloned()).or_else(|| self.structs.contains_key(s).then(|| Ty::Struct(s.into())))
    }
    fn ty(&mut self) -> Res<Ty> {
        let Some(t) = self.type_ahead() else {
            let n = self.next()?.text;
            return Err(format!("{n} isn't a type or name that is known here"));
        };
        self.at += 1;
        if matches!(t, Ty::Texture(_)) && self.eat("<") {
            let inner = self.ty()?;
            self.expect(">")?;
            return match inner {
                Ty::Vec(Base::Float, n) => Ok(Ty::Texture(n)),
                _ => Err("only textures of floats are supported".into()),
            };
        }
        Ok(t)
    }
    fn modifiers(&mut self) {
        while MODIFIERS.contains(&self.peek()) {
            self.at += 1;
        }
    }
    /// `: SEMANTIC`, `: register(t0)` and such.
    fn semantics(&mut self) -> Res<String> {
        let mut out = String::new();
        while self.eat(":") {
            let n = self.name()?;
            if self.eat("(") {
                let r = self.next()?.text;
                while !self.eat(")") {
                    self.next()?;
                }
                if n == "register" {
                    out = r;
                }
            } else {
                out = n.to_uppercase();
            }
        }
        Ok(out)
    }
    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        self.depth += 1;
        if self.depth > 200 {
            return Err("this is nested too deeply".into());
        }
        let r = f(self);
        self.depth -= 1;
        r
    }

    // ---- Declarations ----

    fn file(&mut self) -> Res<()> {
        while self.at < self.t.len() {
            if self.eat(";") {
                continue;
            }
            self.attributes()?;
            match self.peek() {
                "cbuffer" | "tbuffer" => self.buffer()?,
                "struct" => {
                    self.structure()?;
                    self.expect(";")?;
                }
                "typedef" => {
                    self.at += 1;
                    self.modifiers();
                    let t = self.ty()?;
                    let n = self.name()?;
                    let t = self.dimensions(t)?;
                    self.aliases.insert(n, t);
                    self.expect(";")?;
                }
                _ => {
                    self.modifiers();
                    let t = self.ty()?;
                    self.modifiers();
                    if self.ahead(1) == "(" {
                        self.function(t)?;
                    } else {
                        let code = self.declare(t)?;
                        self.out.push_str(&code);
                    }
                }
            }
        }
        Ok(())
    }

    fn attributes(&mut self) -> Res<()> {
        while self.eat("[") {
            while !self.eat("]") {
                self.next()?;
            }
        }
        Ok(())
    }

    /// The first one has the settings from Windows Terminal, in the order they come in there. The names
    /// are up to the shader, so what counts is where each member ends up.
    fn buffer(&mut self) -> Res<()> {
        self.at += 1;
        self.name()?;
        self.semantics()?;
        self.expect("{")?;
        let first = self.buffers == 0;
        self.buffers += 1;
        let mut offset = 0;
        while !self.eat("}") {
            self.modifiers();
            let t = self.ty()?;
            loop {
                let n = self.name()?;
                let t = self.dimensions(t.clone())?;
                self.semantics()?;
                let size = t.size();
                let simple = matches!(t, Ty::Vec(..));
                // Nothing straddles a multiple of four
                if !simple || offset % 4 + size > 4 {
                    offset = offset.div_ceil(4) * 4;
                }
                let v = if first && simple && offset + size <= 8 {
                    let part = &"xyzw"[offset % 4..offset % 4 + size];
                    let s = format!("zz_cb[{}].{part}", offset / 4);
                    let s = match t.base() {
                        Base::Float => s,
                        Base::Uint => format!("floatBitsToUint({s})"),
                        _ => format!("{}(floatBitsToInt({s}))", t.glsl()),
                    };
                    Var { s, ty: t, value: None, time: offset == 0 }
                } else {
                    Var { s: self.zero(&t)?, ty: t, value: None, time: false }
                };
                offset += if simple { size } else { 64 };
                self.scopes[0].insert(n, v);
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        Ok(())
    }

    fn structure(&mut self) -> Res<()> {
        self.at += 1;
        let name = self.name()?;
        self.expect("{")?;
        let mut fields = vec![];
        while !self.eat("}") {
            self.modifiers();
            let t = self.ty()?;
            loop {
                let n = self.name()?;
                let t = self.dimensions(t.clone())?;
                fields.push((n, t, self.semantics()?));
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        let _ = write!(self.out, "struct {} {{", ident(&name));
        for (n, t, _) in &fields {
            let _ = write!(self.out, " {} {};", t.glsl(), ident(n));
        }
        self.out.push_str(" };\n");
        self.structs.insert(name, Struct { fields });
        Ok(())
    }

    /// `[3][4]` after a name. An empty pair is size 0, until the initializer tells.
    fn dimensions(&mut self, t: Ty) -> Res<Ty> {
        let mut dims = vec![];
        while self.eat("[") {
            if self.eat("]") {
                dims.push(0);
                continue;
            }
            let n = self.expr()?.value.filter(|n| (1..=65536).contains(n)).ok_or("the size of an array has to be a constant")?;
            dims.push(n as usize);
            self.expect("]")?;
        }
        if dims.len() > 1 {
            return Err("arrays of arrays aren't supported".into());
        }
        Ok(dims.into_iter().rev().fold(t, |t, n| Ty::Array(Box::new(t), n)))
    }

    /// The names after a type, up to the semicolon.
    fn declare(&mut self, t: Ty) -> Res<String> {
        let mut code = String::new();
        loop {
            let n = self.name()?;
            let mut ty = self.dimensions(t.clone())?;
            let place = self.semantics()?;
            let mut var = Var { s: ident(&n), ty: ty.clone(), value: None, time: false };
            match &ty {
                Ty::Texture(_) => {
                    let slot = place.strip_prefix('t').and_then(|n| n.parse().ok()).unwrap_or(self.textures);
                    self.textures += 1;
                    var.s = format!("zz_tex{}", slot.min(1));
                }
                // Ours are always the same
                Ty::Sampler => {
                    if self.eat("{") {
                        while !self.eat("}") {
                            self.next()?;
                        }
                    }
                }
                Ty::Void => return Err(format!("{n} can't be void")),
                _ => {
                    let init = if self.eat("=") {
                        let v = self.initializer(&ty)?;
                        ty = v.ty.clone();
                        var.value = v.value;
                        v.s
                    } else {
                        self.zero(&ty)?
                    };
                    let _ = writeln!(code, "{} {} = {init};", ty.glsl(), var.s);
                }
            }
            var.ty = ty;
            self.scopes.last_mut().unwrap().insert(n, var);
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        Ok(code)
    }

    fn initializer(&mut self, t: &Ty) -> Res<Ex> {
        if !self.eat("{") {
            let v = self.assignment()?;
            return self.convert(v, t);
        }
        self.deeper(|p| {
            let mut parts: Vec<Ex> = vec![];
            while !p.eat("}") {
                let want = match t {
                    Ty::Array(t, _) => Some((**t).clone()),
                    Ty::Struct(s) => p.structs[s].fields.get(parts.len()).map(|f| f.1.clone()),
                    _ => None,
                };
                let part = match want {
                    Some(t) => p.initializer(&t)?,
                    None => p.assignment()?,
                };
                parts.push(part);
                if !p.eat(",") && p.peek() != "}" {
                    return Err(format!("expected , or }} and found {}", p.peek()));
                }
            }
            match t {
                Ty::Array(e, n) => {
                    let t = Ty::Array(e.clone(), if *n == 0 { parts.len() } else { *n });
                    if t != Ty::Array(e.clone(), parts.len()) || parts.is_empty() {
                        return Err(format!("{} can't start with {} values", t.name(), parts.len()));
                    }
                    Ok(ex(format!("{}({})", t.glsl(), join(&parts)), t))
                }
                Ty::Struct(s) if p.structs[s].fields.len() != parts.len() => Err(format!("{s} has {} fields", p.structs[s].fields.len())),
                _ if !matches!(t, Ty::Struct(_)) && parts.iter().map(|x| x.ty.size()).sum::<usize>() != t.size() => {
                    Err(format!("wrong number of values for {}", t.name()))
                }
                _ => Ok(ex(format!("{}({})", t.glsl(), join(&parts)), t.clone())),
            }
        })
    }

    /// In HLSL, fields and variables without a value are often zero in practice.
    fn zero(&self, t: &Ty) -> Res<String> {
        Ok(match t {
            Ty::Vec(..) => format!("{}(0)", t.glsl()),
            Ty::Mat(..) => format!("{}(0.0)", t.glsl()),
            Ty::Struct(s) => {
                let f: Res<Vec<String>> = self.structs[s].fields.iter().map(|f| self.zero(&f.1)).collect();
                format!("{}({})", t.glsl(), f?.join(", "))
            }
            Ty::Array(e, n) if *n > 0 && *n <= 4096 => format!("{}({})", t.glsl(), vec![self.zero(e)?; *n].join(", ")),
            _ => return Err(format!("{} needs a value", t.name())),
        })
    }

    fn function(&mut self, ret: Ty) -> Res<()> {
        let name = self.name()?;
        self.expect("(")?;
        let mut params: Vec<Param> = vec![];
        if self.peek() == "void" && self.ahead(1) == ")" {
            self.at += 1;
        }
        while !self.eat(")") {
            let mut dir = "in";
            loop {
                self.modifiers();
                match self.peek() {
                    "in" => dir = "in",
                    "out" => dir = "out",
                    "inout" => dir = "inout",
                    _ => break,
                }
                self.at += 1;
            }
            let t = self.ty()?;
            let n = if [",", ")"].contains(&self.peek()) { String::new() } else { self.name()? };
            let t = self.dimensions(t)?;
            let semantic = self.semantics()?;
            let default = if self.eat("=") { Some(self.initializer(&t)?.s) } else { None };
            params.push(Param { name: n, ty: t, dir, semantic, default });
            if !self.eat(",") && self.peek() != ")" {
                return Err(format!("expected , or ) and found {}", self.peek()));
            }
        }
        self.semantics()?;
        let list: Vec<String> = params
            .iter()
            .filter(|p| p.ty != Ty::Sampler)
            .map(|p| match p.dir {
                "in" => format!("{} {}", p.ty.glsl(), ident(&p.name)),
                d => format!("{d} {} {}", p.ty.glsl(), ident(&p.name)),
            })
            .collect();
        let _ = write!(self.out, "{} {}({})", ret.glsl(), ident(&name), list.join(", "));
        let scope =
            params.iter().map(|p| (p.name.clone(), Var { s: ident(&p.name), ty: p.ty.clone(), value: None, time: false })).collect();
        let all = self.functions.entry(name).or_default();
        let same = |f: &Function| f.params.iter().map(|p| &p.ty).eq(params.iter().map(|p| &p.ty));
        if !all.iter().any(same) {
            all.push(Function { params, ret: ret.clone() });
        }
        if self.eat(";") {
            self.out.push_str(";\n");
            return Ok(());
        }
        self.expect("{")?;
        self.ret = ret;
        self.scopes.push(scope);
        let body = self.block()?;
        self.scopes.pop();
        let _ = writeln!(self.out, " {{\n{body}}}");
        Ok(())
    }

    fn entry(&mut self) -> Res<()> {
        let main = self.functions.get("main").and_then(|f| f.first()).ok_or("there is no function named main")?;
        let (ret, params) = (main.ret.clone(), main.params.clone());
        let (mut args, mut before, mut target) = (vec![], String::new(), None);
        let input = |t: &Ty, semantic: &str| {
            match semantic {
                "SV_POSITION" | "SV_POSITION0" | "POSITION" => Some(ex("vec4(zz_p, 0.0, 1.0)", Ty::Vec(Base::Float, 4))),
                "TEXCOORD" | "TEXCOORD0" => Some(ex("(zz_p / zz_rect.zw)", Ty::Vec(Base::Float, 2))),
                _ => None,
            }
            .filter(|e| t.size() <= e.ty.size() && matches!(t, Ty::Vec(..)))
        };
        for (i, p) in params.iter().enumerate() {
            if p.dir != "in" {
                let _ = writeln!(before, "{} zz_a{i} = {};", p.ty.glsl(), self.zero(&p.ty)?);
                if p.semantic.starts_with("SV_TARGET") && target.is_none() {
                    target = Some(ex(format!("zz_a{i}"), p.ty.clone()));
                }
                args.push(format!("zz_a{i}"));
                continue;
            }
            let v = |s: &Self, t: &Ty, sem: &str| match input(t, sem) {
                Some(v) => s.convert(v, t).map(|v| v.s),
                None => s.zero(t),
            };
            args.push(match &p.ty {
                Ty::Struct(s) => {
                    let f: Res<Vec<String>> = self.structs[s].fields.iter().map(|f| v(self, &f.1, &f.2)).collect();
                    format!("{}({})", p.ty.glsl(), f?.join(", "))
                }
                t => v(self, t, &p.semantic)?,
            });
        }
        let mut result = ex(format!("hmain({})", args.join(", ")), ret.clone());
        if ret == Ty::Void {
            let _ = writeln!(before, "{};", result.s);
            result = target.ok_or("main has no result")?;
        } else if let Ty::Struct(s) = &ret {
            let f = self.structs[s].fields.iter().find(|f| f.2.starts_with("SV_TARGET")).ok_or("main has no result")?;
            result = ex(format!("{}.{}", result.s, ident(&f.0)), f.1.clone());
        }
        let color = match result.ty {
            Ty::Vec(Base::Float, 4) => result.s,
            Ty::Vec(_, n @ 1..=3) => format!("vec4({}{}, 1.0)", result.s, ", 0.0".repeat(3 - n)),
            _ => self.convert(result, &Ty::Vec(Base::Float, 4))?.s,
        };
        let _ = write!(
            self.out,
            "void main() {{\nvec2 zz_p = vec2(gl_FragCoord.x - zz_rect.x, zz_rect.y - gl_FragCoord.y);\n{before}zz_out = {color};\n}}\n"
        );
        Ok(())
    }

    // ---- Statements ----

    fn block(&mut self) -> Res<String> {
        let mut out = String::new();
        while !self.eat("}") {
            if self.at >= self.t.len() {
                return Err("a } is missing".into());
            }
            out.push_str(&self.statement()?);
        }
        Ok(out)
    }

    fn scoped(&mut self, f: impl FnOnce(&mut Self) -> Res<String>) -> Res<String> {
        self.scopes.push(HashMap::new());
        let r = self.deeper(f);
        self.scopes.pop();
        r
    }

    fn condition(&mut self) -> Res<String> {
        let e = self.expr()?;
        Ok(self.convert(e, &BOOL)?.s)
    }

    fn statement(&mut self) -> Res<String> {
        self.attributes()?;
        let word = self.peek().to_string();
        if ["{", ";", "if", "for", "while", "do", "return", "break", "continue", "discard", "switch"].contains(&word.as_str()) {
            self.at += 1;
        }
        Ok(match word.as_str() {
            "{" => format!("{{\n{}}}\n", self.scoped(Self::block)?),
            ";" => String::new(),
            "if" => {
                self.expect("(")?;
                let c = self.condition()?;
                self.expect(")")?;
                let mut out = format!("if ({c}) {{\n{}}}", self.scoped(Self::statement)?);
                if self.eat("else") {
                    let _ = write!(out, " else {{\n{}}}", self.scoped(Self::statement)?);
                }
                out + "\n"
            }
            "for" => self.scoped(|p| {
                p.expect("(")?;
                let init = p.statement()?;
                let c = if p.peek() == ";" { "true".into() } else { p.condition()? };
                p.expect(";")?;
                let step = if p.peek() == ")" { String::new() } else { p.expr()?.s };
                p.expect(")")?;
                // Several declarations don't fit in GLSL's own for
                Ok(format!("{{\n{init}for (; {c}; {step}) {{\n{}}}\n}}\n", p.scoped(Self::statement)?))
            })?,
            "while" => {
                self.expect("(")?;
                let c = self.condition()?;
                self.expect(")")?;
                format!("while ({c}) {{\n{}}}\n", self.scoped(Self::statement)?)
            }
            "do" => {
                let body = self.scoped(Self::statement)?;
                self.expect("while")?;
                self.expect("(")?;
                let c = self.condition()?;
                self.expect(")")?;
                self.expect(";")?;
                format!("do {{\n{body}}} while ({c});\n")
            }
            "switch" => {
                self.expect("(")?;
                let v = self.expr()?;
                let v = self.convert(v, &INT)?.s;
                self.expect(")")?;
                self.expect("{")?;
                let body = self.scoped(|p| {
                    let mut out = String::new();
                    while !p.eat("}") {
                        if p.eat("case") {
                            let v = p.expr()?.value.ok_or("a case has to be a constant")?;
                            p.expect(":")?;
                            let _ = writeln!(out, "case {v}:");
                        } else if p.eat("default") {
                            p.expect(":")?;
                            out.push_str("default:\n");
                        } else {
                            out.push_str(&p.statement()?);
                        }
                    }
                    Ok(out)
                })?;
                format!("switch ({v}) {{\n{body}}}\n")
            }
            "return" => {
                if self.eat(";") {
                    return Ok("return;\n".into());
                }
                let e = self.expr()?;
                self.expect(";")?;
                let ret = self.ret.clone();
                format!("return {};\n", self.convert(e, &ret)?.s)
            }
            "break" | "continue" | "discard" => {
                self.expect(";")?;
                format!("{word};\n")
            }
            _ => {
                let start = self.at;
                self.modifiers();
                // `float3(1, 2, 3)` is an expression, and `float3 a` a declaration
                if self.type_ahead().is_some() && self.ahead(1) != "(" {
                    let t = self.ty()?;
                    self.modifiers();
                    return self.declare(t);
                }
                if self.at != start {
                    self.ty()?;
                }
                let e = self.expr()?;
                self.expect(";")?;
                format!("{};\n", e.s)
            }
        })
    }

    // ---- Expressions ----

    fn convert(&self, e: Ex, to: &Ty) -> Res<Ex> {
        if e.ty == *to {
            return Ok(e);
        }
        let fail = || Err(format!("can't convert {} to {}", e.ty.name(), to.name()));
        let s = match (&e.ty, to) {
            (Ty::Vec(_, a), Ty::Vec(_, b)) if *a == 1 || a == b => format!("{}({})", to.glsl(), e.s),
            (Ty::Vec(b, a), Ty::Vec(tb, n)) if a > n => {
                let part = format!("{}.{}", e.s, &"xyzw"[..*n]);
                if b == tb { part } else { format!("{}({part})", to.glsl()) }
            }
            (Ty::Vec(_, 1), Ty::Mat(r, c)) => {
                let row = format!("vec{c}({})", e.s);
                format!("{}({})", to.glsl(), vec![row; *r].join(", "))
            }
            (Ty::Mat(a, b), Ty::Mat(r, c)) if r <= a && c <= b => format!("{}({})", to.glsl(), e.s),
            (Ty::Mat(..), Ty::Vec(_, 1)) => format!("{}({}[0][0])", to.glsl(), e.s),
            (Ty::Mat(2, 2), Ty::Vec(_, 4)) => format!("vec4({0}[0], {0}[1])", e.s),
            (Ty::Vec(_, 4), Ty::Mat(2, 2)) => format!("mat2x2({})", e.s),
            // `(Thing)0` clears it
            (Ty::Vec(_, 1), Ty::Struct(_) | Ty::Array(..)) if e.value == Some(0) => self.zero(to)?,
            _ => return fail(),
        };
        let value = e.value.filter(|_| matches!(to, Ty::Vec(Base::Int | Base::Uint, 1)));
        Ok(Ex { s, ty: to.clone(), value, lvalue: false })
    }

    /// The type both sides of an operator are converted to.
    fn common(&self, a: &Ty, b: &Ty) -> Res<Ty> {
        let base = if a.base() > b.base() { a.base() } else { b.base() };
        Ok(match (a, b) {
            _ if a == b => a.clone(),
            (Ty::Vec(_, n), Ty::Vec(_, m)) => Ty::Vec(base, if *n == 1 || *m == 1 { *n.max(m) } else { *n.min(m) }),
            (Ty::Mat(r, c), Ty::Mat(q, d)) => Ty::Mat(*r.min(q), *c.min(d)),
            (m @ Ty::Mat(..), Ty::Vec(_, 1)) | (Ty::Vec(_, 1), m @ Ty::Mat(..)) => m.clone(),
            _ => return Err(format!("{} and {} don't go together", a.name(), b.name())),
        })
    }

    fn numeric(t: Ty) -> Ty {
        if t.base() == Base::Bool { t.with(Base::Int) } else { t }
    }

    fn operate(&self, op: &str, a: Ex, b: Ex) -> Res<Ex> {
        let value = a.value.zip(b.value).and_then(|(a, b)| fold(op, a, b));
        let t = self.common(&a.ty, &b.ty)?;
        if !matches!(t, Ty::Vec(..) | Ty::Mat(..)) {
            return Err(format!("{op} doesn't work on {}", t.name()));
        }
        let vector = t.size() > 1;
        let mut r = match op {
            "&&" | "||" => {
                let t = t.with(Base::Bool);
                let (a, b) = (self.convert(a, &t)?.s, self.convert(b, &t)?.s);
                match (vector, op) {
                    (false, _) => ex(format!("({a} {op} {b})"), t),
                    (_, "&&") => ex(format!("zz_and({a}, {b})"), t),
                    _ => ex(format!("zz_or({a}, {b})"), t),
                }
            }
            "==" | "!=" | "<" | ">" | "<=" | ">=" => {
                let t = if ["==", "!="].contains(&op) { t } else { Self::numeric(t) };
                if matches!(t, Ty::Mat(..)) {
                    return Err("matrices can't be compared".into());
                }
                let (a, b) = (self.convert(a, &t)?.s, self.convert(b, &t)?.s);
                let f = match op {
                    "==" => "equal",
                    "!=" => "notEqual",
                    "<" => "lessThan",
                    ">" => "greaterThan",
                    "<=" => "lessThanEqual",
                    _ => "greaterThanEqual",
                };
                ex(if vector { format!("{f}({a}, {b})") } else { format!("({a} {op} {b})") }, t.with(Base::Bool))
            }
            "&" | "|" | "^" | "<<" | ">>" => {
                let t = Self::numeric(t);
                if t.base() == Base::Float {
                    return Err(format!("{op} needs whole numbers"));
                }
                ex(format!("({} {op} {})", self.convert(a, &t)?.s, self.convert(b, &t)?.s), t)
            }
            _ => {
                let t = Self::numeric(t);
                let (a, b) = (self.convert(a, &t)?.s, self.convert(b, &t)?.s);
                match (op, &t) {
                    ("%", Ty::Vec(Base::Float, _)) => ex(format!("zz_fmod({a}, {b})"), t),
                    ("%", Ty::Mat(..)) => return Err("% doesn't work on matrices".into()),
                    ("*", Ty::Mat(..)) => ex(format!("matrixCompMult({a}, {b})"), t),
                    _ => ex(format!("({a} {op} {b})"), t),
                }
            }
        };
        r.value = value;
        Ok(r)
    }

    fn expr(&mut self) -> Res<Ex> {
        let mut e = self.assignment()?;
        while self.eat(",") {
            let n = self.assignment()?;
            e = Ex { s: format!("({}, {})", e.s, n.s), ..ex("", n.ty) };
        }
        Ok(e)
    }

    fn assignment(&mut self) -> Res<Ex> {
        self.deeper(|p| {
            let a = p.ternary()?;
            let op = p.peek().to_string();
            let Some(op) = op.strip_suffix('=').filter(|o| o.is_empty() || binary(o).is_some_and(|b| b != 6 && b != 7)) else {
                return Ok(a);
            };
            if ["<", ">"].contains(&op) {
                return Ok(a);
            }
            p.at += 1;
            if !a.lvalue {
                return Err("this can't be changed".into());
            }
            let mut b = p.assignment()?;
            if !op.is_empty() {
                b = p.operate(op, a.clone(), b)?;
            }
            let b = p.convert(b, &a.ty)?;
            Ok(ex(format!("({} = {})", a.s, b.s), a.ty))
        })
    }

    fn ternary(&mut self) -> Res<Ex> {
        let c = self.binary_expr(0)?;
        if !self.eat("?") {
            return Ok(c);
        }
        let a = self.assignment()?;
        self.expect(":")?;
        let b = self.assignment()?;
        let mut t = self.common(&a.ty, &b.ty)?;
        let n = c.ty.size();
        if n > 1 {
            // One choice for each component
            t = Ty::Vec(Base::Float, n);
            let c = self.convert(c, &Ty::Vec(Base::Bool, n))?;
            return Ok(ex(format!("mix({}, {}, {})", self.convert(b, &t)?.s, self.convert(a, &t)?.s, c.s), t));
        }
        let c = self.convert(c, &BOOL)?;
        Ok(ex(format!("({} ? {} : {})", c.s, self.convert(a, &t)?.s, self.convert(b, &t)?.s), t))
    }

    fn binary_expr(&mut self, min: u8) -> Res<Ex> {
        let mut a = self.unary()?;
        while let Some(p) = binary(self.peek()).filter(|p| *p >= min) {
            let op = self.next()?.text;
            let b = self.binary_expr(p + 1)?;
            a = self.operate(&op, a, b)?;
        }
        Ok(a)
    }

    fn unary(&mut self) -> Res<Ex> {
        self.deeper(|p| {
            for op in ["-", "+", "!", "~", "++", "--"] {
                if !p.eat(op) {
                    continue;
                }
                let e = p.unary()?;
                if !matches!(e.ty, Ty::Vec(..) | Ty::Mat(..)) {
                    return Err(format!("{op} doesn't work on {}", e.ty.name()));
                }
                return Ok(match op {
                    "+" => e,
                    "!" => {
                        let t = e.ty.with(Base::Bool);
                        let value = e.value.map(|v| (v == 0) as i64);
                        let e = p.convert(e, &t)?;
                        Ex { value, ..ex(if t.size() > 1 { format!("not({})", e.s) } else { format!("(!{})", e.s) }, t) }
                    }
                    "++" | "--" if !e.lvalue => return Err("this can't be changed".into()),
                    _ => {
                        let t = Self::numeric(e.ty.clone());
                        let value = e.value.filter(|_| op == "-").and_then(i64::checked_neg);
                        Ex { value, ..ex(format!("({op}{})", p.convert(e, &t)?.s), t) }
                    }
                });
            }
            // A cast
            if p.peek() == "(" {
                let start = p.at;
                p.at += 1;
                p.modifiers();
                if p.type_ahead().is_some() && [")", "["].contains(&p.ahead(1)) {
                    let t = p.ty()?;
                    let t = p.dimensions(t)?;
                    p.expect(")")?;
                    let e = p.unary()?;
                    return p.convert(e, &t);
                }
                p.at = start;
            }
            p.postfix()
        })
    }

    fn postfix(&mut self) -> Res<Ex> {
        let mut e = self.primary()?;
        loop {
            if self.eat("[") {
                let i = self.expr()?;
                self.expect("]")?;
                if let Ty::Texture(n) = e.ty {
                    let at = self.convert(i, &Ty::Vec(Base::Int, 2))?;
                    e = self.texel(ex(format!("zz_load({}, {}, 0)", e.s, at.s), Ty::Vec(Base::Float, 4)), n)?;
                    continue;
                }
                let i = self.convert(i, &INT)?;
                let t = match &e.ty {
                    Ty::Vec(b, n) if *n > 1 => Ty::Vec(*b, 1),
                    Ty::Mat(_, c) => Ty::Vec(Base::Float, *c),
                    Ty::Array(t, _) => (**t).clone(),
                    t => return Err(format!("{} has no parts to pick from", t.name())),
                };
                e = Ex { s: format!("{}[{}]", e.s, i.s), ty: t, value: None, lvalue: e.lvalue };
            } else if self.eat(".") {
                let n = self.name()?;
                e = if self.peek() == "(" { self.method(e, &n)? } else { self.member(e, &n)? };
            } else if ["++", "--"].contains(&self.peek()) {
                let op = self.next()?.text;
                if !e.lvalue {
                    return Err("this can't be changed".into());
                }
                e = ex(format!("({}{op})", e.s), e.ty);
            } else {
                return Ok(e);
            }
        }
    }

    fn member(&self, e: Ex, n: &str) -> Res<Ex> {
        let fail = || Err(format!("{} has no {n}", e.ty.name()));
        match &e.ty {
            Ty::Struct(s) => match self.structs[s].fields.iter().find(|f| f.0 == n) {
                Some(f) => Ok(Ex { s: format!("{}.{}", e.s, ident(n)), ty: f.1.clone(), value: None, lvalue: e.lvalue }),
                None => fail(),
            },
            Ty::Vec(b, size) => {
                let set = if n.contains(['r', 'g', 'b', 'a']) { "rgba" } else { "xyzw" };
                let at: Option<Vec<usize>> = n.chars().map(|c| set.find(c).filter(|i| i < size)).collect();
                let Some(at) = at.filter(|a| a.len() <= 4) else { return fail() };
                let t = Ty::Vec(*b, at.len());
                if *size == 1 {
                    // GLSL has no parts of a single number
                    return Ok(if at.len() == 1 { e } else { ex(format!("{}({})", t.glsl(), e.s), t) });
                }
                let twice = at.iter().enumerate().any(|(i, a)| at[..i].contains(a));
                Ok(Ex { s: format!("{}.{n}", e.s), ty: t, value: None, lvalue: e.lvalue && !twice })
            }
            Ty::Mat(r, c) => {
                // `_m01` counts from zero, and `_12` from one
                let (digits, first) = n.strip_prefix("_m").map(|d| (d, b'0')).or(n.strip_prefix('_').map(|d| (d, b'1'))).unwrap_or(("", 0));
                let &[y, x] = digits.as_bytes() else { return fail() };
                let (y, x) = (y.wrapping_sub(first) as usize, x.wrapping_sub(first) as usize);
                if y >= *r || x >= *c {
                    return fail();
                }
                Ok(Ex { s: format!("{}[{y}][{x}]", e.s), ty: FLOAT, value: None, lvalue: e.lvalue })
            }
            _ => fail(),
        }
    }

    fn arguments(&mut self) -> Res<Vec<Ex>> {
        self.expect("(")?;
        let mut out = vec![];
        while !self.eat(")") {
            out.push(self.assignment()?);
            if !self.eat(",") && self.peek() != ")" {
                return Err(format!("expected , or ) and found {}", self.peek()));
            }
        }
        Ok(out)
    }

    fn texel(&self, e: Ex, n: usize) -> Res<Ex> {
        self.convert(e, &Ty::Vec(Base::Float, n))
    }

    fn method(&mut self, e: Ex, n: &str) -> Res<Ex> {
        let Ty::Texture(size) = e.ty else { return Err(format!("{} has no {n}", e.ty.name())) };
        let t = e.s;
        let mut a = self.arguments()?;
        let v = |k| Ty::Vec(Base::Float, k);
        if n == "GetDimensions" {
            // Either the width and height, or those of a mip level and how many there are
            let values: &[&str] = match a.len() {
                2 => &["textureSize(T, 0).x", "textureSize(T, 0).y"],
                4 => &["", "textureSize(T, 0).x", "textureSize(T, 0).y", "1"],
                _ => return Err("GetDimensions takes 2 or 4 arguments".into()),
            };
            let mut out = vec![];
            for (a, s) in a.into_iter().zip(values).filter(|(_, s)| !s.is_empty()) {
                if !a.lvalue {
                    return Err("GetDimensions needs variables to write to".into());
                }
                out.push(format!("{} = {}", a.s, self.convert(ex(s.replace('T', &t), INT), &a.ty)?.s));
            }
            return Ok(ex(format!("({})", out.join(", ")), Ty::Void));
        }
        if n == "Load" {
            if a.is_empty() || a.len() > 2 {
                return Err("Load takes 1 or 2 arguments".into());
            }
            let at = self.convert(a.remove(0), &Ty::Vec(Base::Int, 3))?.s;
            let offset = match a.pop() {
                Some(o) => format!(" + {}", self.convert(o, &Ty::Vec(Base::Int, 2))?.s),
                None => String::new(),
            };
            return self.texel(ex(format!("zz_load({t}, {at}.xy{offset}, {at}.z)"), v(4)), size);
        }
        // The arguments after the place to look at
        let (f, more): (_, &[usize]) = match n {
            "Sample" => ("texture", &[]),
            "SampleLevel" => ("textureLod", &[1]),
            "SampleBias" => ("texture", &[1]),
            "SampleGrad" => ("textureGrad", &[2, 2]),
            _ => return Err(format!("{n} isn't supported on textures")),
        };
        if a.len() < 2 + more.len() || a.len() > 3 + more.len() || a[0].ty != Ty::Sampler {
            return Err(format!("wrong arguments for {n}"));
        }
        let mut a = a.into_iter().skip(1);
        let mut at = self.convert(a.next().unwrap(), &v(2))?.s;
        let mut rest = String::new();
        for k in more {
            let _ = write!(rest, ", {}", self.convert(a.next().unwrap(), &v(*k))?.s);
        }
        if let Some(o) = a.next() {
            // GLSL only takes constants for this
            at = format!("({at} + {} / vec2(textureSize({t}, 0)))", self.convert(o, &v(2))?.s);
        }
        self.texel(ex(format!("{f}({t}, {at}{rest})"), v(4)), size)
    }

    fn primary(&mut self) -> Res<Ex> {
        let t = self.next()?;
        match t.kind {
            Kind::Number => return literal(&t.text),
            Kind::Punct if t.text == "(" => {
                let e = self.expr()?;
                self.expect(")")?;
                return Ok(Ex { s: format!("({})", e.s), ..e });
            }
            Kind::Ident => {}
            _ => return Err(format!("unexpected {}", t.text)),
        }
        if ["true", "false"].contains(&t.text.as_str()) {
            return Ok(Ex { value: Some((t.text == "true") as i64), ..ex(t.text, BOOL) });
        }
        if self.peek() == "(" {
            self.at -= 1;
            if let Some(ty) = self.type_ahead() {
                self.at += 1;
                return self.construct(ty);
            }
            self.at += 1;
            return self.call(&t.text);
        }
        match self.scopes.iter().rev().find_map(|s| s.get(&t.text)) {
            Some(v) => {
                self.animated |= v.time;
                Ok(Ex { s: v.s.clone(), ty: v.ty.clone(), value: v.value, lvalue: !v.s.starts_with("zz_") && !v.s.contains('(') })
            }
            None => Err(format!("{} isn't known here", t.text)),
        }
    }

    fn construct(&mut self, t: Ty) -> Res<Ex> {
        let mut a = self.arguments()?;
        if a.len() == 1 {
            return self.convert(a.remove(0), &t);
        }
        if !matches!(t, Ty::Vec(..) | Ty::Mat(..)) || a.iter().any(|a| !matches!(a.ty, Ty::Vec(..))) {
            return Err(format!("wrong arguments for {}", t.name()));
        }
        let n: usize = a.iter().map(|a| a.ty.size()).sum();
        if n != t.size() {
            return Err(format!("{} takes {} numbers, not {n}", t.name(), t.size()));
        }
        Ok(ex(format!("{}({})", t.glsl(), join(&a)), t))
    }

    fn call(&mut self, name: &str) -> Res<Ex> {
        let a = self.arguments()?;
        if self.functions.contains_key(name) {
            return self.call_own(name, a);
        }
        let n = a.len();
        let count = |want: usize| if n == want { Ok(()) } else { Err(format!("{name} takes {want} arguments, not {n}")) };
        let all = |s: &Self| -> Res<Ty> {
            let first = a.first().ok_or_else(|| format!("{name} needs arguments"))?.ty.clone();
            a.iter().skip(1).try_fold(first, |t, a| s.common(&t, &a.ty))
        };
        let numbers = |s: &Self, a: &[Ex], t: &Ty| -> Res<String> {
            if !matches!(t, Ty::Vec(..)) {
                return Err(format!("{name} doesn't work on {}", t.name()));
            }
            let l: Res<Vec<Ex>> = a.iter().map(|a| s.convert(a.clone(), t)).collect();
            Ok(join(&l?))
        };
        if let Some((_, f, want)) = SAME.iter().find(|f| f.0 == name) {
            count(*want)?;
            let t = all(self)?.with(Base::Float);
            return Ok(ex(format!("({f}({}))", numbers(self, &a, &t)?), t));
        }
        match name {
            "abs" | "min" | "max" | "clamp" => {
                count(match name {
                    "abs" => 1,
                    "clamp" => 3,
                    _ => 2,
                })?;
                let t = Self::numeric(all(self)?);
                let args = numbers(self, &a, &t)?;
                // There is no abs for unsigned numbers
                Ok(ex(if name == "abs" && t.base() == Base::Uint { args } else { format!("{name}({args})") }, t))
            }
            "sign" => {
                count(1)?;
                let t = all(self)?;
                Ok(ex(format!("{}(sign({}))", t.with(Base::Int).glsl(), numbers(self, &a, &t.with(Base::Float))?), t.with(Base::Int)))
            }
            "mad" | "fma" => {
                count(3)?;
                let mut a = a.into_iter();
                let (x, y, z) = (a.next().unwrap(), a.next().unwrap(), a.next().unwrap());
                self.operate("+", self.operate("*", x, y)?, z)
            }
            "dot" | "distance" | "length" => {
                count(if name == "length" { 1 } else { 2 })?;
                let t = all(self)?.with(Base::Float);
                Ok(ex(format!("{name}({})", numbers(self, &a, &t)?), FLOAT))
            }
            "cross" => {
                count(2)?;
                let t = Ty::Vec(Base::Float, 3);
                Ok(ex(format!("cross({})", numbers(self, &a, &t)?), t))
            }
            "refract" => {
                count(3)?;
                let t = self.common(&a[0].ty, &a[1].ty)?.with(Base::Float);
                let eta = self.convert(a[2].clone(), &FLOAT)?.s;
                Ok(ex(format!("refract({}, {eta})", numbers(self, &a[..2], &t)?), t))
            }
            "any" | "all" => {
                count(1)?;
                let t = a[0].ty.with(Base::Bool);
                let s = numbers(self, &a, &t)?;
                Ok(ex(if t.size() > 1 { format!("{name}({s})") } else { s }, BOOL))
            }
            "isnan" | "isinf" | "isfinite" => {
                count(1)?;
                let t = a[0].ty.with(Base::Float);
                let s = numbers(self, &a, &t)?;
                let b = t.with(Base::Bool);
                if name != "isfinite" {
                    return Ok(ex(format!("{name}({s})"), b));
                }
                let f = |f: &str| ex(format!("{f}({s})"), b.clone());
                let bad = self.operate("||", f("isnan"), f("isinf"))?.s;
                Ok(ex(if b.size() > 1 { format!("not({bad})") } else { format!("(!{bad})") }, b))
            }
            "clip" => {
                count(1)?;
                let t = a[0].ty.with(Base::Float);
                Ok(ex(format!("zz_clip({})", numbers(self, &a, &t)?), Ty::Void))
            }
            "sincos" => {
                count(3)?;
                if !a[1].lvalue || !a[2].lvalue {
                    return Err("sincos needs variables to write to".into());
                }
                let t = a[0].ty.with(Base::Float);
                let x = numbers(self, &a[..1], &t)?;
                let s = self.convert(ex(format!("sin({x})"), t.clone()), &a[1].ty)?.s;
                let c = self.convert(ex(format!("cos({x})"), t), &a[2].ty)?.s;
                Ok(ex(format!("({} = {s}, {} = {c})", a[1].s, a[2].s), Ty::Void))
            }
            "modf" | "ldexp" => {
                count(2)?;
                let t = a[0].ty.with(Base::Float);
                if name == "ldexp" {
                    return Ok(ex(format!("({} * exp2({}))", numbers(self, &a[..1], &t)?, numbers(self, &a[1..], &t)?), t));
                }
                if !a[1].lvalue || a[1].ty != t {
                    return Err("modf needs a variable of the same type to write to".into());
                }
                Ok(ex(format!("modf({}, {})", numbers(self, &a[..1], &t)?, a[1].s), t))
            }
            "asfloat" | "asint" | "asuint" => {
                count(1)?;
                let to = match name {
                    "asfloat" => Base::Float,
                    "asint" => Base::Int,
                    _ => Base::Uint,
                };
                let (t, s) = (a[0].ty.clone(), &a[0].s);
                Ok(match (t.base(), to) {
                    (Base::Float, Base::Int) => ex(format!("floatBitsToInt({s})"), t.with(to)),
                    (Base::Float, Base::Uint) => ex(format!("floatBitsToUint({s})"), t.with(to)),
                    (Base::Int, Base::Float) => ex(format!("intBitsToFloat({s})"), t.with(to)),
                    (Base::Uint, Base::Float) => ex(format!("uintBitsToFloat({s})"), t.with(to)),
                    _ => ex(format!("{}({s})", t.with(to).glsl()), t.with(to)),
                })
            }
            "transpose" | "determinant" => {
                count(1)?;
                match a[0].ty {
                    Ty::Mat(r, c) if name == "transpose" => Ok(ex(format!("transpose({})", a[0].s), Ty::Mat(c, r))),
                    Ty::Mat(r, c) if r == c => Ok(ex(format!("determinant({})", a[0].s), FLOAT)),
                    _ => Err(format!("{name} needs a matrix")),
                }
            }
            "mul" => {
                count(2)?;
                let (x, y) = (a[0].clone(), a[1].clone());
                let v = |n| Ty::Vec(Base::Float, n);
                match (&x.ty, &y.ty) {
                    // The other way around, as they are transposed
                    (Ty::Mat(r, c), Ty::Mat(q, d)) if c == q => Ok(ex(format!("({} * {})", y.s, x.s), Ty::Mat(*r, *d))),
                    (Ty::Mat(r, c), Ty::Vec(_, n)) if n >= c && *n > 1 => {
                        Ok(ex(format!("({} * {})", self.convert(y.clone(), &v(*c))?.s, x.s), v(*r)))
                    }
                    (Ty::Vec(_, n), Ty::Mat(r, c)) if n >= r && *n > 1 => {
                        Ok(ex(format!("({} * {})", y.s, self.convert(x.clone(), &v(*r))?.s), v(*c)))
                    }
                    (Ty::Vec(_, n), Ty::Vec(_, m)) if *n > 1 && *m > 1 => {
                        let t = v(*n.min(m));
                        Ok(ex(format!("dot({})", numbers(self, &a, &t)?), FLOAT))
                    }
                    (Ty::Vec(_, 1), Ty::Mat(..)) | (Ty::Mat(..), Ty::Vec(_, 1)) | (Ty::Vec(..), Ty::Vec(..)) => self.operate("*", x, y),
                    _ => Err(format!("mul can't multiply {} and {}", x.ty.name(), y.ty.name())),
                }
            }
            _ => Err(format!("there is no function named {name}")),
        }
    }

    /// Call a function of the shader's own: the one whose parameters need the least conversion.
    fn call_own(&self, name: &str, a: Vec<Ex>) -> Res<Ex> {
        let cost = |f: &Function| -> Option<usize> {
            let mut sum = 0;
            for (i, p) in f.params.iter().enumerate() {
                let Some(a) = a.get(i) else {
                    p.default.as_ref()?;
                    continue;
                };
                if a.ty != p.ty && !(matches!((&a.ty, &p.ty), (Ty::Texture(_), Ty::Texture(_)))) {
                    self.convert(a.clone(), &p.ty).ok()?;
                    sum += if a.ty.size() == p.ty.size() { 1 } else { 10 };
                }
            }
            (a.len() <= f.params.len()).then_some(sum)
        };
        let all = &self.functions[name];
        let f = all.iter().filter_map(|f| cost(f).map(|c| (c, f))).min_by_key(|f| f.0).map(|f| f.1);
        let f =
            f.ok_or_else(|| format!("{name} can't be called with ({})", a.iter().map(|a| a.ty.name()).collect::<Vec<_>>().join(", ")))?;
        let mut args = vec![];
        for (i, p) in f.params.iter().enumerate().filter(|(_, p)| p.ty != Ty::Sampler) {
            args.push(match a.get(i) {
                None => p.default.clone().unwrap(),
                Some(a) if matches!(p.ty, Ty::Texture(_)) => a.s.clone(),
                Some(a) if p.dir != "in" && (!a.lvalue || a.ty != p.ty) => {
                    return Err(format!("{name} needs a variable of type {} for {}", p.ty.name(), p.name));
                }
                Some(a) => self.convert(a.clone(), &p.ty)?.s,
            });
        }
        Ok(ex(format!("{}({})", ident(name), args.join(", ")), f.ret.clone()))
    }
}

fn join(l: &[Ex]) -> String {
    l.iter().map(|e| e.s.as_str()).collect::<Vec<_>>().join(", ")
}

fn literal(s: &str) -> Res<Ex> {
    let fail = || format!("{s} isn't a number");
    let hex = s.starts_with("0x") || s.starts_with("0X");
    if hex || s.bytes().all(|b| b.is_ascii_digit() || b"uUlL".contains(&b)) {
        let v = int_value(s).ok_or_else(fail)?;
        return Ok(if s.contains(['u', 'U']) || v > i32::MAX as i64 {
            Ex { value: Some(v), ..ex(format!("{}u", v as u32), Ty::Vec(Base::Uint, 1)) }
        } else {
            Ex { value: Some(v), ..ex(v.to_string(), INT) }
        });
    }
    let v: f32 = s.trim_end_matches(['f', 'F', 'h', 'H', 'l', 'L']).parse().map_err(|_| fail())?;
    Ok(ex(format!("{v:?}"), FLOAT))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: &str = "Texture2D shaderTexture; SamplerState samplerState;
        cbuffer PixelShaderSettings { float Time; float Scale; float2 Resolution; float4 Background; };\n";

    fn go(body: &str) -> Res<Translated> {
        translate(&format!("{TOP}{body}"), &|n| (n == "more.hlsl").then(|| "#define MORE 3\n".into()))
    }
    /// What `main` returns, for one that does nothing else.
    fn expr(e: &str) -> String {
        let r = go(&format!("float4 main(float4 p : SV_POSITION, float2 t : TEXCOORD) : SV_TARGET {{ return {e}; }}"));
        let g = r.unwrap_or_else(|x| panic!("{e}: {x}")).glsl;
        g.split("return ").last().unwrap().split(";\n").next().unwrap().into()
    }
    fn error(body: &str) -> String {
        go(body).err().unwrap_or_else(|| panic!("no error for {body}"))
    }

    #[test]
    fn types_are_converted_where_glsl_would_not() {
        assert_eq!(expr("1"), "vec4(1)");
        assert_eq!(expr("float4(t * p, 0, 1)"), "vec4((ht * hp.xy), 0, 1)");
        assert_eq!(expr("p * 2"), "(hp * vec4(2))");
        assert_eq!(expr("p % 5 / 5"), "(zz_fmod(hp, vec4(5)) / vec4(5))");
        assert_eq!(expr("max(0, p)"), "max(vec4(0), hp)");
        assert_eq!(expr("lerp(p, 0, t.x)"), "(mix(hp, vec4(0), vec4(ht.x)))");
        assert_eq!(expr("t.x.xxxx"), "vec4(ht.x)");
        assert_eq!(expr("(t.x > 1 && 2) ? 1.0f : p"), "((((ht.x > float(1)) && bool(2))) ? vec4(1.0) : hp)");
        assert_eq!(expr("p > 0 ? 1 : p"), "mix(hp, vec4(1), greaterThan(hp, vec4(0)))");
        assert_eq!(expr("mul(float2x2(1, 2, 3, 4), t).xyxy"), "(ht * mat2x2(1, 2, 3, 4)).xyxy");
    }

    #[test]
    fn settings_are_found_by_their_place() {
        let r = go("float4 main() : SV_TARGET { return Background * Resolution.y; }").unwrap();
        assert!(r.glsl.contains("(zz_cb[1].xyzw * vec4(zz_cb[0].zw.y))") && !r.animated, "{}", r.glsl);
        assert!(go("float4 main() : SV_TARGET { return Time; }").unwrap().animated);
        let own = "cbuffer B { float a, b; float2 c; float3 d; };\nfloat4 main() : SV_TARGET { return a + d.z; }";
        let r = translate(own, &|_| None).unwrap();
        assert!(r.animated && r.glsl.contains("(zz_cb[0].x + zz_cb[1].xyz.z)"), "{}", r.glsl);
    }

    #[test]
    fn preprocessor() {
        let r = go("#include \"more.hlsl\"
            #define TWICE(x) ((x) * 2) /* a
            comment */
            #define N 2 + \\
              MORE
            #if defined(MORE) && MORE >= 3
            static const int COUNT = MORE + 1;
            #elif 1
            nonsense
            #else
            nonsense
            #endif
            #ifdef NOPE
            #if 1 / 0
            #endif
            nonsense
            #endif
            float4 main() : SV_TARGET { float w[COUNT] = { 1, 2, 3, 4 }; return TWICE(w[N - 2]); }")
        .unwrap();
        assert!(r.glsl.contains("float[4] hw = float[4](float(1), float(2), float(3), float(4));"), "{}", r.glsl);
        assert!(r.glsl.contains("((hw[((2 + 3) - 2)]) * float(2))"), "{}", r.glsl);
        assert!(error("#define LOOP LOOP2\n#define LOOP2 LOOP\nfloat4 main() : SV_TARGET { return LOOP; }").contains("LOOP isn't known"));
    }

    #[test]
    fn mistakes_say_where_they_are() {
        // Two lines come before these
        for (body, line, what) in [
            ("float4 main() : SV_TARGET\n{\n vec4 c = 1;\n return c;\n}", 5, "vec4"),
            ("float4 main() : SV_TARGET { return float2(1, 2); }", 3, "can't convert float2 to float4"),
            ("float4 main() : SV_TARGET { return nope(1); }", 3, "no function named nope"),
            ("float4 main() : SV_TARGET { Time = 1; return 1; }", 3, "can't be changed"),
            ("float4 main() : SV_TARGET { return 1;", 3, "missing"),
            ("float f(float3 a) { return a.x; }", 3, "no function named main"),
        ] {
            let e = error(body);
            assert!(e.starts_with(&format!("line {line}:")) && e.contains(what), "{e}");
        }
        assert!(error("#include \"gone.hlsl\"").contains("gone.hlsl"));
        assert!(error(&format!("float4 main() : SV_TARGET {{ return {}1; }}", "(".repeat(100_000))).contains("deeply"));
    }

    #[test]
    fn a_shader_with_a_bit_of_everything() {
        let r = translate(include_str!("../assets/tests/everything.hlsl"), &|_| None).unwrap_or_else(|e| panic!("{e}"));
        assert!(!r.animated);
        // The overload for float4, which calls the one for float3
        assert!(r.glsl.contains("float hluma(vec4 hc) {\nreturn hluma(hc.rgb);"), "{}", r.glsl);
        assert!(r.glsl.contains("hwarp(huv, 0.03);") && r.glsl.contains("hPS(vec4(zz_p, 0.0, 1.0), (zz_p / zz_rect.zw))"), "{}", r.glsl);
    }

    #[test]
    fn nonsense_never_panics() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let good = format!(
            "{TOP}#define F(x) sin(x)\nstruct S {{ float2 a; }};\nfloat g(inout S s, float b[2]) {{ s.a.x++; return b[1]; }}
            float4 main(float4 p : SV_POSITION, float2 t : TEXCOORD) : SV_TARGET {{ S s = (S)0; float b[2] = {{ 1, 2 }}; float3x3 m = 1;
            for (int i = 0; i < 3; i++) {{ if (i % 2 == 0) continue; p.xy += g(s, b) * F(t); }} m[1] = 2; p = m._m00 ? p : 1;
            return shaderTexture.Sample(samplerState, t, int2(1, 2)) + p.wzyx; }}"
        );
        translate(&good, &|_| None).unwrap_or_else(|e| panic!("{e}"));
        let words: Vec<&str> = good.split_inclusive(|c: char| !c.is_alphanumeric()).collect();
        for _ in 0..3000 {
            let mut w = words.clone();
            for _ in 0..1 + next(4) {
                let (a, b) = (next(w.len()), next(w.len()));
                match next(3) {
                    0 => w.swap(a, b),
                    1 => w[a] = w[b],
                    _ => drop(w.remove(a)),
                }
            }
            let _ = translate(&w.concat(), &|_| None);
        }
    }
}
