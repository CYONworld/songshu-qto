use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum Expr {
    Number(f64),
    Var(String),
    UnaryMinus(Box<Expr>),
    Percent(Box<Expr>),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    Percent,
    LParen,
    RParen,
    Comma,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
}

pub fn preprocess_formula(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut comment_end: Option<char> = None;

    for ch in raw.chars() {
        if let Some(end_ch) = comment_end {
            if ch == end_ch {
                comment_end = None;
            }
            continue;
        }
        match ch {
            '[' => comment_end = Some(']'),
            '【' => comment_end = Some('】'),
            '{' => comment_end = Some('}'),
            '（' => out.push('('),
            '）' => out.push(')'),
            '×' => out.push('*'),
            '÷' => out.push('/'),
            '＋' => out.push('+'),
            '－' => out.push('-'),
            '，' => out.push(','),
            '．' => out.push('.'),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }

    if let Some(end_ch) = comment_end {
        return Err(format!("注释括号未闭合，缺少 '{end_ch}'"));
    }
    Ok(out)
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_digit() || ch == '.' {
            let start = i;
            let mut has_dot = ch == '.';
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == '.' && !has_dot {
                    has_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let num_str: String = chars[start..i].iter().collect();
            let val: f64 = num_str
                .parse()
                .map_err(|_| format!("无法识别的数字 '{num_str}'"))?;
            tokens.push(Token::Number(val));
            continue;
        }

        if is_ident_start(ch) {
            let start = i;
            i += 1;
            while i < chars.len() && is_ident_continue(chars[i]) {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            tokens.push(Token::Ident(ident));
            continue;
        }

        match ch {
            '+' => { tokens.push(Token::Plus); i += 1; }
            '-' => { tokens.push(Token::Minus); i += 1; }
            '*' => { tokens.push(Token::Star); i += 1; }
            '/' => { tokens.push(Token::Slash); i += 1; }
            '^' => { tokens.push(Token::Caret); i += 1; }
            '%' => { tokens.push(Token::Percent); i += 1; }
            '(' => { tokens.push(Token::LParen); i += 1; }
            ')' => { tokens.push(Token::RParen); i += 1; }
            ',' => { tokens.push(Token::Comma); i += 1; }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Le); i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(Token::Ne); i += 2;
                } else {
                    tokens.push(Token::Lt); i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ge); i += 2;
                } else {
                    tokens.push(Token::Gt); i += 1;
                }
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Eq); i += 2;
                } else {
                    tokens.push(Token::Eq); i += 1;
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ne); i += 2;
                } else {
                    return Err("不支持单独的 '!' 符号，不等于请用 '!=' 或 '<>'".into());
                }
            }
            other => return Err(format!("算式中包含未识别字符 '{other}'")),
        }
    }
    Ok(tokens)
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || (!c.is_ascii() && !is_reserved_punct(c))
}

fn is_ident_continue(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

fn is_reserved_punct(c: char) -> bool {
    matches!(
        c,
        '+' | '-' | '*' | '/' | '^' | '%' | '(' | ')' | ',' | '<' | '>' | '=' | '!' | '.'
            | '[' | ']' | '【' | '】' | '{' | '}' | '（' | '）' | '×' | '÷' | '＋' | '－'
            | '，' | '．'
    )
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_expr()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Lt => BinOp::Lt,
                Token::Gt => BinOp::Gt,
                Token::Le => BinOp::Le,
                Token::Ge => BinOp::Ge,
                Token::Eq => BinOp::Eq,
                Token::Ne => BinOp::Ne,
                _ => break,
            };
            self.next();
            let right = self.parse_expr()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_term()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let right = self.parse_term()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_power()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                _ => break,
            };
            self.next();
            let right = self.parse_power()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_power(&mut self) -> Result<Expr, String> {
        let base = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.next();
            let exp = self.parse_power()?;
            return Ok(Expr::Binary { op: BinOp::Pow, left: Box::new(base), right: Box::new(exp) });
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::Plus) => { self.next(); self.parse_unary() }
            Some(Token::Minus) => {
                self.next();
                let inner = self.parse_unary()?;
                Ok(Expr::UnaryMinus(Box::new(inner)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        while matches!(self.peek(), Some(Token::Percent)) {
            self.next();
            expr = Expr::Percent(Box::new(expr));
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::Number(v)) => Ok(Expr::Number(v)),
            Some(Token::Ident(name)) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_comparison()?);
                            match self.peek() {
                                Some(Token::Comma) => { self.next(); }
                                Some(Token::RParen) => break,
                                _ => return Err(format!("函数 {name} 参数列表缺少 ',' 或 ')'")),
                            }
                        }
                    }
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err(format!("函数 {name} 缺少右括号 ')'"));
                    }
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Var(name))
                }
            }
            Some(Token::LParen) => {
                let inner = self.parse_comparison()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err("括号未闭合，缺少 ')'".into());
                }
                Ok(inner)
            }
            Some(other) => Err(format!("意外的语法符号: {other:?}")),
            None => Err("算式不完整，末尾缺少数值或表达式".into()),
        }
    }
}

pub fn parse_formula(raw: &str) -> Result<Option<Expr>, String> {
    let cleaned = preprocess_formula(raw)?;
    if cleaned.is_empty() {
        return Ok(None);
    }
    let tokens = tokenize(&cleaned)?;
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_comparison()?;
    if parser.pos < parser.tokens.len() {
        return Err("算式存在多余符号，请检查是否缺少运算符 '*' 或 '+'".into());
    }
    Ok(Some(expr))
}

pub fn collect_vars(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Number(_) => {}
        Expr::Var(v) => out.push(v.clone()),
        Expr::UnaryMinus(e) | Expr::Percent(e) => collect_vars(e, out),
        Expr::Binary { left, right, .. } => {
            collect_vars(left, out);
            collect_vars(right, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                collect_vars(a, out);
            }
        }
    }
}

/// 提取公式模板中的 `{占位符}` 名称（按出现顺序，含重复，名称已 trim）。
/// 无闭合 `}` 的 `{`、空占位 `{}` 不计入；校验完整性见 `validate_mapping`。
pub fn extract_placeholders(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    replace_placeholders(raw, |name| {
        out.push(name.to_string());
        None
    });
    out
}

/// 逐个替换 `{占位符}`：闭包返回 `Some(值)` 时替换，`None` 时原样保留 `{名称}`。
/// 占位符名称传给闭包前已 trim；`{}` 与未闭合的 `{` 原样保留。
pub(crate) fn replace_placeholders<F: FnMut(&str) -> Option<String>>(raw: &str, mut f: F) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel) = raw[i + 1..].find('}') {
                let name = raw[i + 1..i + 1 + rel].trim();
                if !name.is_empty() && !name.contains('{') {
                    if let Some(v) = f(name) {
                        out.push_str(&v);
                        i = i + 1 + rel + 1;
                        continue;
                    }
                }
            }
        }
        // '{' / '}' 为 ASCII，按 char 推进以免切碎多字节字符
        let ch_len = raw[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&raw[i..i + ch_len]);
        i += ch_len;
    }
    out
}

pub fn eval_expr(expr: &Expr, vars: &HashMap<String, f64>) -> Result<f64, String> {
    match expr {
        Expr::Number(v) => Ok(*v),
        Expr::Var(name) => {
            if let Some(v) = vars.get(name) {
                return Ok(*v);
            }
            let upper = name.to_ascii_uppercase();
            if upper == "PI" {
                return Ok(std::f64::consts::PI);
            }
            if let Some(v) = vars.get(&upper) {
                return Ok(*v);
            }
            Err(format!("未定义的变量或行号 '{name}'"))
        }
        Expr::UnaryMinus(e) => Ok(-eval_expr(e, vars)?),
        Expr::Percent(e) => Ok(eval_expr(e, vars)? * 0.01),
        Expr::Binary { op, left, right } => {
            let l = eval_expr(left, vars)?;
            let r = eval_expr(right, vars)?;
            match op {
                BinOp::Add => Ok(l + r),
                BinOp::Sub => Ok(l - r),
                BinOp::Mul => Ok(l * r),
                BinOp::Div => {
                    if r.abs() < 1e-12 { Err("除数不能为 0".into()) } else { Ok(l / r) }
                }
                BinOp::Pow => Ok(l.powf(r)),
                BinOp::Lt => Ok(if l < r { 1.0 } else { 0.0 }),
                BinOp::Gt => Ok(if l > r { 1.0 } else { 0.0 }),
                BinOp::Le => Ok(if l <= r { 1.0 } else { 0.0 }),
                BinOp::Ge => Ok(if l >= r { 1.0 } else { 0.0 }),
                BinOp::Eq => Ok(if (l - r).abs() < 1e-9 { 1.0 } else { 0.0 }),
                BinOp::Ne => Ok(if (l - r).abs() >= 1e-9 { 1.0 } else { 0.0 }),
            }
        }
        Expr::Call { name, args } => eval_call(name, args, vars),
    }
}

fn check_argc(name: &str, args: &[Expr], expected: usize) -> Result<(), String> {
    if args.len() != expected {
        Err(format!("函数 {name} 需要 {expected} 个参数，实际传入 {} 个", args.len()))
    } else {
        Ok(())
    }
}

fn eval_call(name: &str, args: &[Expr], vars: &HashMap<String, f64>) -> Result<f64, String> {
    let uname = name.to_ascii_uppercase();
    match uname.as_str() {
        "PI" => { check_argc(&uname, args, 0)?; Ok(std::f64::consts::PI) }
        "SQRT" => {
            check_argc(&uname, args, 1)?;
            let x = eval_expr(&args[0], vars)?;
            if x < 0.0 { return Err("SQRT 参数不能为负数".into()); }
            Ok(x.sqrt())
        }
        "ABS" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.abs()) }
        "INT" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.floor()) }
        "ROUND" => {
            check_argc(&uname, args, 2)?;
            let x = eval_expr(&args[0], vars)?;
            let n = eval_expr(&args[1], vars)? as i32;
            let f = 10f64.powi(n);
            Ok((x * f).round() / f)
        }
        "ROUNDUP" => {
            check_argc(&uname, args, 2)?;
            let x = eval_expr(&args[0], vars)?;
            let n = eval_expr(&args[1], vars)? as i32;
            let f = 10f64.powi(n);
            Ok(if x >= 0.0 { (x * f).ceil() / f } else { (x * f).floor() / f })
        }
        "ROUNDDOWN" => {
            check_argc(&uname, args, 2)?;
            let x = eval_expr(&args[0], vars)?;
            let n = eval_expr(&args[1], vars)? as i32;
            let f = 10f64.powi(n);
            Ok((x * f).trunc() / f)
        }
        "POWER" => {
            check_argc(&uname, args, 2)?;
            Ok(eval_expr(&args[0], vars)?.powf(eval_expr(&args[1], vars)?))
        }
        "MOD" => {
            check_argc(&uname, args, 2)?;
            let a = eval_expr(&args[0], vars)?;
            let b = eval_expr(&args[1], vars)?;
            if b.abs() < 1e-12 { return Err("MOD 第二参数不能为 0".into()); }
            Ok(a - b * (a / b).floor())
        }
        "MAX" => {
            if args.is_empty() { return Err("MAX 至少需要 1 个参数".into()); }
            let mut m = f64::NEG_INFINITY;
            for a in args { m = m.max(eval_expr(a, vars)?); }
            Ok(m)
        }
        "MIN" => {
            if args.is_empty() { return Err("MIN 至少需要 1 个参数".into()); }
            let mut m = f64::INFINITY;
            for a in args { m = m.min(eval_expr(a, vars)?); }
            Ok(m)
        }
        "SUM" => {
            let mut s = 0.0;
            for a in args { s += eval_expr(a, vars)?; }
            Ok(s)
        }
        "IF" => {
            check_argc(&uname, args, 3)?;
            if eval_expr(&args[0], vars)?.abs() > 1e-9 {
                eval_expr(&args[1], vars)
            } else {
                eval_expr(&args[2], vars)
            }
        }
        "SIND" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.to_radians().sin()) }
        "COSD" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.to_radians().cos()) }
        "TAND" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.to_radians().tan()) }
        "SIN" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.sin()) }
        "COS" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.cos()) }
        "TAN" => { check_argc(&uname, args, 1)?; Ok(eval_expr(&args[0], vars)?.tan()) }
        "TRAPEZOID" => {
            check_argc(&uname, args, 3)?;
            Ok((eval_expr(&args[0], vars)? + eval_expr(&args[1], vars)?) * eval_expr(&args[2], vars)? * 0.5)
        }
        "PRISMOID" => {
            check_argc(&uname, args, 5)?;
            let a1 = eval_expr(&args[0], vars)?;
            let b1 = eval_expr(&args[1], vars)?;
            let a2 = eval_expr(&args[2], vars)?;
            let b2 = eval_expr(&args[3], vars)?;
            let h = eval_expr(&args[4], vars)?;
            Ok((h / 6.0) * (a1 * b1 + a2 * b2 + (a1 + a2) * (b1 + b2)))
        }
        "CIRCLE_S" => {
            check_argc(&uname, args, 1)?;
            let d = eval_expr(&args[0], vars)?;
            Ok(std::f64::consts::PI * (d * 0.5).powi(2))
        }
        "CIRCLE_C" => {
            check_argc(&uname, args, 1)?;
            Ok(std::f64::consts::PI * eval_expr(&args[0], vars)?)
        }
        "REBAR_W" => {
            check_argc(&uname, args, 1)?;
            let d = eval_expr(&args[0], vars)?;
            Ok(0.00617 * d * d)
        }
        "PIPE_INSU" => {
            check_argc(&uname, args, 3)?;
            let d = eval_expr(&args[0], vars)?;
            let delta = eval_expr(&args[1], vars)?;
            let len = eval_expr(&args[2], vars)?;
            Ok(std::f64::consts::PI * (d + 1.033 * delta) * 1.033 * delta * len)
        }
        _ => Err(format!("未知函数 '{name}'")),
    }
}

pub fn to_excel_formula(expr: &Expr, var_cell_map: &HashMap<String, String>) -> Result<String, String> {
    match expr {
        Expr::Number(v) => Ok(format!("{v}")),
        Expr::Var(name) => {
            if let Some(cell) = var_cell_map.get(name) {
                return Ok(cell.clone());
            }
            let upper = name.to_ascii_uppercase();
            if upper == "PI" {
                return Ok("PI()".into());
            }
            if let Some(cell) = var_cell_map.get(&upper) {
                return Ok(cell.clone());
            }
            Err(format!("导出 Excel 时未找到变量 '{name}' 对应的单元格"))
        }
        Expr::UnaryMinus(e) => Ok(format!("(-{})", to_excel_formula(e, var_cell_map)?)),
        Expr::Percent(e) => Ok(format!("({}*0.01)", to_excel_formula(e, var_cell_map)?)),
        Expr::Binary { op, left, right } => {
            let l = to_excel_formula(left, var_cell_map)?;
            let r = to_excel_formula(right, var_cell_map)?;
            let sym = match op {
                BinOp::Add => "+", BinOp::Sub => "-", BinOp::Mul => "*", BinOp::Div => "/",
                BinOp::Pow => "^", BinOp::Lt => "<", BinOp::Gt => ">", BinOp::Le => "<=",
                BinOp::Ge => ">=", BinOp::Eq => "=", BinOp::Ne => "<>",
            };
            Ok(format!("({l}{sym}{r})"))
        }
        Expr::Call { name, args } => {
            let uname = name.to_ascii_uppercase();
            let ex_args: Vec<String> = args
                .iter()
                .map(|a| to_excel_formula(a, var_cell_map))
                .collect::<Result<_, _>>()?;
            match uname.as_str() {
                "SIND" => Ok(format!("SIN(RADIANS({}))", ex_args[0])),
                "COSD" => Ok(format!("COS(RADIANS({}))", ex_args[0])),
                "TAND" => Ok(format!("TAN(RADIANS({}))", ex_args[0])),
                "TRAPEZOID" => Ok(format!("((({}) + ({}))*({})/2)", ex_args[0], ex_args[1], ex_args[2])),
                "PRISMOID" => Ok(format!(
                    "(({})/6*(({})*({})+({})*({})+((({}) + ({}))*(({}) + ({})))))",
                    ex_args[4], ex_args[0], ex_args[1], ex_args[2], ex_args[3], ex_args[0], ex_args[2], ex_args[1], ex_args[3]
                )),
                "CIRCLE_S" => Ok(format!("(PI()*POWER(({})/2,2))", ex_args[0])),
                "CIRCLE_C" => Ok(format!("(PI()*({}))", ex_args[0])),
                "REBAR_W" => Ok(format!("(0.00617*POWER({},2))", ex_args[0])),
                "PIPE_INSU" => Ok(format!(
                    "(PI()*(({}) + 1.033*({}))*1.033*({})*({}))",
                    ex_args[0], ex_args[1], ex_args[1], ex_args[2]
                )),
                _ => Ok(format!("{}({})", uname, ex_args.join(","))),
            }
        }
    }
}