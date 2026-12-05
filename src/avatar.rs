//! Math-formula avatars.
//!
//! A *quality win* over the Python original, which used `eval()` on a formula
//! string (insecure and unportable). Here we build a small **recursive-descent
//! parser** over the restricted namespace the design allows:
//!
//!   functions: sin cos tan sqrt exp log arcsin arccos arctan   (1-arg)
//!              mod(a,b)  pow(a,b)  max(a,b)  min(a,b)          (2-arg)
//!              abs(x)  round(x)                                 (1-arg)
//!   variables: X Y T R   (T = atan2(Y,X), R = sqrt(X^2+Y^2))
//!   constant : pi
//!
//! Anything else (unknown identifiers, `__import__`, a stray `open`, etc.) is
//! rejected gracefully — the caller falls back to a transparent PNG so the
//! frontend shows the coloured-initial circle instead.

use std::f64::consts::PI;

use image::{Rgba, RgbaImage};

/// Variables available to a formula, precomputed for one (x, y) grid point.
#[derive(Clone, Copy)]
struct Env {
    x: f64,
    y: f64,
    t: f64,
    r: f64,
}

impl Env {
    fn new(x: f64, y: f64) -> Self {
        Env {
            x,
            y,
            t: y.atan2(x),
            r: (x * x + y * y).sqrt(),
        }
    }
}

// ── Lexer ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Tok {
    Num(f64),
    Ident,
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    LParen,
    RParen,
    Comma,
    Eof,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    ident: Option<String>,
}

impl<'a> Lexer<'a> {
    fn new(s: &'a str) -> Self {
        Lexer {
            bytes: s.as_bytes(),
            pos: 0,
            ident: None,
        }
    }

    fn next(&mut self) -> Tok {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Tok::Eof;
        }
        let c = self.bytes[self.pos];
        self.ident = None;
        match c {
            b'+' => {
                self.pos += 1;
                Tok::Plus
            }
            b'-' => {
                self.pos += 1;
                Tok::Minus
            }
            b'*' => {
                self.pos += 1;
                Tok::Star
            }
            b'/' => {
                self.pos += 1;
                Tok::Slash
            }
            b'^' => {
                self.pos += 1;
                Tok::Caret
            }
            b'(' => {
                self.pos += 1;
                Tok::LParen
            }
            b')' => {
                self.pos += 1;
                Tok::RParen
            }
            b',' => {
                self.pos += 1;
                Tok::Comma
            }
            _ if c.is_ascii_digit() || c == b'.' => {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'.')
                {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
                match s.parse::<f64>() {
                    Ok(n) => Tok::Num(n),
                    Err(_) => Tok::Eof,
                }
            }
            _ if c.is_ascii_alphabetic() => {
                let start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphanumeric() {
                    self.pos += 1;
                }
                self.ident =
                    Some(std::str::from_utf8(&self.bytes[start..self.pos]).unwrap().to_string());
                Tok::Ident
            }
            _ => {
                self.pos = self.bytes.len();
                Tok::Eof
            }
        }
    }
}

// ── Parser / evaluator ─────────────────────────────────────────────────────

type F = Box<dyn Fn(Env) -> f64>;

struct Parser<'a> {
    lx: Lexer<'a>,
    /// The current (next-to-consume) token. `advance()` moves to the next.
    cur: Tok,
    /// Identifier text carried by the current token when it is `Tok::Ident`.
    ident: Option<String>,
    /// The function name, stashed by primary() so call() can recover it after
    /// primary has consumed the identifier token.
    fn_name: Option<String>,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        let mut p = Parser {
            lx: Lexer::new(s),
            cur: Tok::Eof,
            ident: None,
            fn_name: None,
        };
        p.advance();
        p
    }

    /// Move to the next token, recording its identifier (if any).
    fn advance(&mut self) {
        self.cur = self.lx.next();
        self.ident = self.lx.ident.clone();
    }

    /// Parse and evaluate the full expression. Returns a reusable evaluator.
    fn parse(&mut self) -> Result<F, ()> {
        let e = self.expr()?;
        if self.cur != Tok::Eof {
            return Err(());
        }
        Ok(e)
    }

    // expr := term (('+'|'-') term)*
    fn expr(&mut self) -> Result<F, ()> {
        let mut lhs = self.term()?;
        loop {
            match self.cur {
                Tok::Plus | Tok::Minus => {
                    let sign = if self.cur == Tok::Plus { 1.0 } else { -1.0 };
                    self.advance();
                    let rhs = self.term()?;
                    let prev = std::mem::replace(&mut lhs, Box::new(|_| 0.0));
                    lhs = Box::new(move |e: Env| prev(e) + sign * rhs(e));
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    // term := factor (('*'|'/') factor)*
    fn term(&mut self) -> Result<F, ()> {
        let mut lhs = self.factor()?;
        loop {
            match self.cur {
                Tok::Star | Tok::Slash => {
                    let is_div = self.cur == Tok::Slash;
                    self.advance();
                    let rhs = self.factor()?;
                    let prev = std::mem::replace(&mut lhs, Box::new(|_| 0.0));
                    lhs = if is_div {
                        Box::new(move |e: Env| prev(e) / rhs(e))
                    } else {
                        Box::new(move |e: Env| prev(e) * rhs(e))
                    };
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    // factor := unary ('^' factor)?      (right-assoc power)
    fn factor(&mut self) -> Result<F, ()> {
        let mut base = self.unary()?;
        if self.cur == Tok::Caret {
            self.advance();
            let exp = self.factor()?;
            let b = std::mem::replace(&mut base, Box::new(|_| 0.0));
            return Ok(Box::new(move |e: Env| b(e).powf(exp(e))));
        }
        Ok(base)
    }

    // unary := ('-'|'+') unary | call
    fn unary(&mut self) -> Result<F, ()> {
        match self.cur {
            Tok::Minus => {
                self.advance();
                let e = self.unary()?;
                Ok(Box::new(move |x: Env| -e(x)))
            }
            Tok::Plus => {
                self.advance();
                self.unary()
            }
            _ => self.call(),
        }
    }

    // call := primary ( '(' arglist ')' )?
    fn call(&mut self) -> Result<F, ()> {
        // A known function identifier followed by '(' is a call; a '(' after a
        // number/paren-group is grouping. primary() sets fn_name for a function
        // identifier, so we test it *after* primary has run.
        let base = self.primary()?;
        if self.cur == Tok::LParen {
            self.advance(); // '('
            let mut args: Vec<F> = Vec::new();
            if self.cur != Tok::RParen {
                args.push(self.expr()?);
                while self.cur == Tok::Comma {
                    self.advance();
                    args.push(self.expr()?);
                }
            }
            if self.cur != Tok::RParen {
                return Err(());
            }
            self.advance(); // ')'
            if let Some(name) = self.fn_name.take() {
                // A function call: build the call from the name + parsed args.
                return build_call(name, args);
            }
            // A parenthesized group: the inner expression IS the value.
            return Ok(args.into_iter().next().unwrap_or(base));
        }
        Ok(base)
    }

    // primary := number | '(' expr ')' | identifier(variable|constant|function)
    fn primary(&mut self) -> Result<F, ()> {
        let tok = self.cur; // peek, do not consume
        let ident = self.ident.clone();
        match tok {
            Tok::Num(n) => {
                let v = n;
                self.advance();
                Ok(Box::new(move |_e: Env| v))
            }
            Tok::LParen => {
                self.advance(); // '('
                let e = self.expr()?;
                if self.cur != Tok::RParen {
                    return Err(());
                }
                self.advance(); // ')'
                Ok(e)
            }
            Tok::Ident => {
                let name = ident.unwrap_or_default().to_lowercase();
                self.advance();
                match name.as_str() {
                    "x" => Ok(Box::new(|e: Env| e.x)),
                    "y" => Ok(Box::new(|e: Env| e.y)),
                    "t" => Ok(Box::new(|e: Env| e.t)),
                    "r" => Ok(Box::new(|e: Env| e.r)),
                    "pi" => Ok(Box::new(|_e: Env| PI)),
                    _ => {
                        if is_known_fn(&name) {
                            self.fn_name = Some(name);
                            Ok(Box::new(|_| 0.0))
                        } else {
                            Err(()) // unknown identifier -> reject safely
                        }
                    }
                }
            }
            _ => Err(()),
        }
    }
}

fn is_known_fn(name: &str) -> bool {
    matches!(
        name,
        "sin" | "cos" | "tan" | "sqrt" | "exp" | "log"
            | "arcsin" | "arccos" | "arctan" | "abs" | "round"
            | "mod" | "pow" | "max" | "min"
    )
}

/// Build a function call from its name and parsed argument expressions.
/// Returns `Err(())` on an arity mismatch (e.g. `sin()`, `max(x)`), so the
/// caller falls back to a transparent PNG rather than panicking.
fn build_call(name: String, args: Vec<F>) -> Result<F, ()> {
    // 1-arg helper: exactly one arg, build `f(a(x))`.
    let one = |f: fn(f64) -> f64, args: Vec<F>| -> Result<F, ()> {
        if args.len() != 1 {
            return Err(());
        }
        let a = args.into_iter().next().expect("len==1");
        Ok(Box::new(move |e: Env| f(a(e))))
    };
    // 2-arg helper: exactly two args.
    let two = |f: fn(f64, f64) -> f64, mut args: Vec<F>| -> Result<F, ()> {
        if args.len() != 2 {
            return Err(());
        }
        let a = args.remove(0);
        let b = args.remove(0);
        Ok(Box::new(move |e: Env| f(a(e), b(e))))
    };
    match name.as_str() {
        "sin" => one(f64::sin, args),
        "cos" => one(f64::cos, args),
        "tan" => one(f64::tan, args),
        "sqrt" => one(f64::sqrt, args),
        "exp" => one(f64::exp, args),
        "log" => one(f64::ln, args),
        "arcsin" => one(f64::asin, args),
        "arccos" => one(f64::acos, args),
        "arctan" => one(f64::atan, args),
        "abs" => one(f64::abs, args),
        "round" => one(|v| v.round(), args),
        "mod" => two(|a, b| a.rem_euclid(b), args),
        "pow" => two(|a, b| a.powf(b), args),
        "max" => two(f64::max, args),
        "min" => two(f64::min, args),
        _ => Err(()),
    }
}

// ── Rendering ──────────────────────────────────────────────────────────────

/// Parse `formula` and evaluate it over a `res x res` grid on [-1.5, 1.5]^2.
/// Returns the normalized 0..1 luminance field, or None on any parse/eval
/// failure (the caller falls back to a transparent PNG).
fn evaluate_field(formula: &str, res: usize) -> Option<Vec<f64>> {
    let mut p = Parser::new(formula);
    let eval = p.parse().ok()?;

    let step = if res > 1 {
        3.0 / (res as f64 - 1.0)
    } else {
        0.0
    };
    // Compute all values first, track max for normalization.
    let mut raw = Vec::with_capacity(res * res);
    for yi in 0..res {
        let y = -1.5 + yi as f64 * step;
        for xi in 0..res {
            let x = -1.5 + xi as f64 * step;
            let e = Env::new(x, y);
            let v = eval(e);
            // clip(v, 0, None)
            raw.push(if v.is_finite() && v > 0.0 { v } else { 0.0 });
        }
    }
    let vmax = raw.iter().cloned().fold(0.0f64, f64::max);
    if !vmax.is_finite() || vmax <= 0.0 {
        return None;
    }
    Some(raw.iter().map(|v| v / vmax).collect())
}

/// Parse `#rrggbb` into 0..1 floats. Falls back to the design's default.
fn parse_color(color: &str) -> (f64, f64, f64) {
    let c = color.trim().trim_start_matches('#');
    let default = (0x58 as f64 / 255.0, 0xa6 as f64 / 255.0, 0xff as f64 / 255.0);
    if c.len() != 6 {
        return default;
    }
    let bytes = c.as_bytes();
    let ok = |a: &[u8]| a.iter().all(|b| b.is_ascii_hexdigit());
    if !ok(&bytes[0..2]) || !ok(&bytes[2..4]) || !ok(&bytes[4..6]) {
        return default;
    }
    (
        u8::from_str_radix(&c[0..2], 16).map(|v| v as f64 / 255.0).unwrap_or(default.0),
        u8::from_str_radix(&c[2..4], 16).map(|v| v as f64 / 255.0).unwrap_or(default.1),
        u8::from_str_radix(&c[4..6], 16).map(|v| v as f64 / 255.0).unwrap_or(default.2),
    )
}

/// Render an agent's math formula to a `res x res` PNG, matching the Python
/// canvas math exactly: luminance normalized to its max, tinted by `color`,
/// on a dark background (r 0.06, g 0.08, b 0.12 at the dark end). Returns PNG
/// bytes, or None on any failure (caller sends a transparent fallback PNG).
pub fn render_avatar(formula: &str, color: &str, res: usize) -> Option<Vec<u8>> {
    let lum = evaluate_field(formula, res)?;
    let (cr, cg, cb) = parse_color(color);

    let mut img = RgbaImage::new(res as u32, res as u32);
    for (flat, l) in lum.iter().enumerate() {
        let yi = flat / res; // row
        let xi = flat % res; // col
        // Python: canvas[yi, xi, ch] = 0.06*(1-lum) + lum*rgb[ch]
        // (origin="lower" in matplotlib; we mirror by writing top row = y=+1.5)
        let lum = *l;
        let r = 0.06 * (1.0 - lum) + lum * cr;
        let g = 0.08 * (1.0 - lum) + lum * cg;
        let b = 0.12 * (1.0 - lum) + lum * cb;
        let px = Rgba([(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, 255]);
        // mirror vertically to match matplotlib's origin="lower"
        let yy = (res - 1 - yi) as u32;
        img.put_pixel(xi as u32, yy, px);
    }

    let mut out: std::io::Cursor<Vec<u8>> = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple() {
        let f = evaluate_field("X + 1", 4).unwrap();
        assert_eq!(f.len(), 16);
        // X ranges -1.5..1.5, +1 -> -0.5..2.5, normalized 0..1
        assert!(f.iter().any(|&v| (v - 1.0).abs() < 1e-9));
    }

    #[test]
    fn rejects_unknown_ident() {
        assert!(evaluate_field("__import__('os')", 4).is_none());
        assert!(evaluate_field("foo(X)", 4).is_none());
        assert!(evaluate_field("open(X)", 4).is_none());
    }

    #[test]
    fn rejects_bad_syntax() {
        assert!(evaluate_field("X +", 4).is_none());
        assert!(evaluate_field("sin(X", 4).is_none());
        assert!(evaluate_field("", 4).is_none());
        assert!(evaluate_field("sin()", 4).is_none()); // zero-arg fn
    }

    #[test]
    fn two_arg_functions() {
        assert!(evaluate_field("max(X, Y)", 4).is_some());
        assert!(evaluate_field("mod(X, Y)", 4).is_some());
        assert!(evaluate_field("pow(X, 2)", 4).is_some());
    }

    #[test]
    fn all_zero_is_none() {
        assert!(evaluate_field("X * 0", 4).is_none());
    }

    #[test]
    fn render_produces_png() {
        let png = render_avatar("abs(R - cos(3*T))", "#58a6ff", 32).unwrap();
        assert!(png.len() > 8);
        assert_eq!(&png[0..4], &[0x89, b'P', b'N', b'G']);
    }
}

