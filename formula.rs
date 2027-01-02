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
    // beta.22 输入容错：全角数字/字母运算符、x 当乘号、首尾等号
    // （如「２x３＝」「=2*3」）自动转换，不再报错。x/X 仅当左侧是
    // 数字/右括号/% 且右侧是数字/左括号时才作乘号，变量名含 x
    // （如 max、x1）不受影响。
    let chars: Vec<char> = raw.chars().collect();
    let mut normalized = String::with_capacity(raw.len());
    for (i, &ch) in chars.iter().enumerate() {
        let prev = normalized.chars().last();
        let next = chars.get(i + 1).copied();
        let mapped = match ch {
            '０'..='９' => char::from_u32(ch as u32 - '０' as u32 + '0' as u32).unwrap(),
            '＊' => '*',
            '／' => '/',
            '＾' => '^',
            '％' => '%',
            '（' => '(',
            '）' => ')',
            '＋' => '+',
            '－' => '-',
            '＝' => '=',
            'ｘ' | 'Ｘ' => 'x',
            'x' | 'X'
                if prev.is_some_and(|c| c.is_ascii_digit() || c == ')' || c == '%')
                    && next.is_some_and(|c| {
                        c.is_ascii_digit() || ('０'..='９').contains(&c) || c == '(' || c == '（'
                    }) =>
            {
                '*'
            }
            c => c,
        };
        normalized.push(mapped);
    }
    let trimmed = normalized
        .trim()
        .trim_start_matches('=')
        .trim_end_matches('=');
    let mut out = String::with_capacity(trimmed.len());
    let mut comment_end: Option<char> = None;

    for ch in trimmed.chars() {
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
            '+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            '-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            '*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            '/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            '^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            '%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Le);
                    i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(Token::Ne);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Eq);
                    i += 2;
                } else {
                    tokens.push(Token::Eq);
                    i += 1;
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ne);
                    i += 2;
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
        '+' | '-'
            | '*'
            | '/'
            | '^'
            | '%'
            | '('
            | ')'
            | ','
            | '<'
            | '>'
            | '='
            | '!'
            | '.'
            | '['
            | ']'
            | '【'
            | '】'
            | '{'
            | '}'
            | '（'
            | '）'
            | '×'
            | '÷'
            | '＋'
            | '－'
            | '，'
            | '．'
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
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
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
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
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
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_power(&mut self) -> Result<Expr, String> {
        let base = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.next();
            let exp = self.parse_power()?;
            return Ok(Expr::Binary {
                op: BinOp::Pow,
                left: Box::new(base),
                right: Box::new(exp),
            });
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::Plus) => {
                self.next();
                self.parse_unary()
            }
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
                                Some(Token::Comma) => {
                                    self.next();
                                }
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
pub(crate) fn replace_placeholders<F: FnMut(&str) -> Option<String>>(
    raw: &str,
    mut f: F,
) -> String {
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
                    if r.abs() < 1e-12 {
                        Err("除数不能为 0".into())
                    } else {
                        Ok(l / r)
                    }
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
        Err(format!(
            "函数 {name} 需要 {expected} 个参数，实际传入 {} 个",
            args.len()
        ))
    } else {
        Ok(())
    }
}

fn eval_call(name: &str, args: &[Expr], vars: &HashMap<String, f64>) -> Result<f64, String> {
    let uname = name.to_ascii_uppercase();
    match uname.as_str() {
        "PI" => {
            check_argc(&uname, args, 0)?;
            Ok(std::f64::consts::PI)
        }
        "SQRT" => {
            check_argc(&uname, args, 1)?;
            let x = eval_expr(&args[0], vars)?;
            if x < 0.0 {
                return Err("SQRT 参数不能为负数".into());
            }
            Ok(x.sqrt())
        }
        "ABS" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.abs())
        }
        "INT" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.floor())
        }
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
            Ok(if x >= 0.0 {
                (x * f).ceil() / f
            } else {
                (x * f).floor() / f
            })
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
            if b.abs() < 1e-12 {
                return Err("MOD 第二参数不能为 0".into());
            }
            Ok(a - b * (a / b).floor())
        }
        "MAX" => {
            if args.is_empty() {
                return Err("MAX 至少需要 1 个参数".into());
            }
            let mut m = f64::NEG_INFINITY;
            for a in args {
                m = m.max(eval_expr(a, vars)?);
            }
            Ok(m)
        }
        "MIN" => {
            if args.is_empty() {
                return Err("MIN 至少需要 1 个参数".into());
            }
            let mut m = f64::INFINITY;
            for a in args {
                m = m.min(eval_expr(a, vars)?);
            }
            Ok(m)
        }
        "SUM" => {
            let mut s = 0.0;
            for a in args {
                s += eval_expr(a, vars)?;
            }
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
        "SIND" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.to_radians().sin())
        }
        "COSD" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.to_radians().cos())
        }
        "TAND" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.to_radians().tan())
        }
        "SIN" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.sin())
        }
        "COS" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.cos())
        }
        "TAN" => {
            check_argc(&uname, args, 1)?;
            Ok(eval_expr(&args[0], vars)?.tan())
        }
        "TRAPEZOID" => {
            check_argc(&uname, args, 3)?;
            Ok((eval_expr(&args[0], vars)? + eval_expr(&args[1], vars)?)
                * eval_expr(&args[2], vars)?
                * 0.5)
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

pub fn to_excel_formula(
    expr: &Expr,
    var_cell_map: &HashMap<String, String>,
) -> Result<String, String> {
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
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "/",
                BinOp::Pow => "^",
                BinOp::Lt => "<",
                BinOp::Gt => ">",
                BinOp::Le => "<=",
                BinOp::Ge => ">=",
                BinOp::Eq => "=",
                BinOp::Ne => "<>",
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
                "TRAPEZOID" => Ok(format!(
                    "((({}) + ({}))*({})/2)",
                    ex_args[0], ex_args[1], ex_args[2]
                )),
                "PRISMOID" => Ok(format!(
                    "(({})/6*(({})*({})+({})*({})+((({}) + ({}))*(({}) + ({})))))",
                    ex_args[4],
                    ex_args[0],
                    ex_args[1],
                    ex_args[2],
                    ex_args[3],
                    ex_args[0],
                    ex_args[2],
                    ex_args[1],
                    ex_args[3]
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
// ---------------------------------------------------------------------------
// 公式编辑自动补全（纯函数，UI 后续接入）
// ---------------------------------------------------------------------------

/// 一条补全候选。`kind` 取值：`"function"`（内置函数）/ `"param"`（工程参数）/
/// `"measurement"`（量测变量），供 UI 区分图标与插入行为（如函数后补 `(`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    /// 插入文本：函数名 / 参数名 / 量测变量名（不含括号）。
    pub text: String,
    /// 说明：函数为签名 + 中文释义，参数/量测为类别说明。
    pub detail: String,
    pub kind: String,
}

/// 内置函数表：与 `eval_call` 的分支一一对应，顺序一致，便于核对完整性。
/// 新增函数时两处都要加。
const BUILTIN_FUNCTIONS: &[(&str, &str)] = &[
    ("PI", "PI() 圆周率"),
    ("SQRT", "SQRT(x) 开平方"),
    ("ABS", "ABS(x) 绝对值"),
    ("INT", "INT(x) 向下取整"),
    ("ROUND", "ROUND(x,n) 四舍五入到 n 位小数"),
    ("ROUNDUP", "ROUNDUP(x,n) 向上舍入到 n 位小数"),
    ("ROUNDDOWN", "ROUNDDOWN(x,n) 向下舍入到 n 位小数"),
    ("POWER", "POWER(x,y) 幂 x^y"),
    ("MOD", "MOD(a,b) 取余"),
    ("MAX", "MAX(a,b,...) 最大值"),
    ("MIN", "MIN(a,b,...) 最小值"),
    ("SUM", "SUM(a,b,...) 求和"),
    ("IF", "IF(cond,then,else) 条件选择"),
    ("SIND", "SIND(deg) 正弦（角度）"),
    ("COSD", "COSD(deg) 余弦（角度）"),
    ("TAND", "TAND(deg) 正切（角度）"),
    ("SIN", "SIN(rad) 正弦（弧度）"),
    ("COS", "COS(rad) 余弦（弧度）"),
    ("TAN", "TAN(rad) 正切（弧度）"),
    ("TRAPEZOID", "TRAPEZOID(a,b,h) 梯形面积 (a+b)*h/2"),
    ("PRISMOID", "PRISMOID(a1,b1,a2,b2,h) 拟柱体体积"),
    ("CIRCLE_S", "CIRCLE_S(d) 圆面积（d 为直径）"),
    ("CIRCLE_C", "CIRCLE_C(d) 圆周长（d 为直径）"),
    ("REBAR_W", "REBAR_W(d) 钢筋每米重量 kg/m（d 为直径 mm）"),
    (
        "PIPE_INSU",
        "PIPE_INSU(d,delta,len) 管道保温体积（管径/保温厚/长度）",
    ),
];

const MAX_COMPLETIONS: usize = 12;

/// 把 `cursor`（字节偏移）钳制到 `[0, input.len()]` 内的字符边界。
fn clamp_cursor(input: &str, cursor: usize) -> usize {
    let mut c = cursor.min(input.len());
    while c > 0 && !input.is_char_boundary(c) {
        c -= 1;
    }
    c
}

/// 光标前当前标识符片段的起始字节偏移：字母/数字/下划线/中文
/// （`char::is_alphanumeric` 含中文等 Unicode 字母）连续段。
fn fragment_start(input: &str, cursor: usize) -> usize {
    let mut start = cursor;
    for (i, ch) in input[..cursor].char_indices().rev() {
        if ch.is_alphanumeric() || ch == '_' {
            start = i;
        } else {
            break;
        }
    }
    start
}

/// 公式自动补全候选。
///
/// - `cursor` 为字节偏移，越界或落在多字节字符中间时自动钳制到字符边界。
/// - 取光标前标识符片段（字母/数字/下划线/中文），对内置函数、参数名、
///   量测变量名做大小写不敏感匹配：前缀匹配优先，包含匹配次之；同一档内
///   顺序为参数 → 量测 → 函数（用户自有名称优先于内置函数）。
/// - 无片段时返回参数 + 全部函数（不含量测，避免列表被量测 ID 淹没）。
/// - 纯数字片段视为数字字面量，返回空（避免输数字时弹出量测建议）。
/// - 结果去重（按文本大小写不敏感，保留先出现者），上限 12 条。
pub fn formula_completions(
    input: &str,
    cursor: usize,
    params: &[String],
    measurements: &[String],
) -> Vec<CompletionItem> {
    let cursor = clamp_cursor(input, cursor);
    let start = fragment_start(input, cursor);
    let fragment = &input[start..cursor];

    if !fragment.is_empty() && fragment.bytes().all(|b| b.is_ascii_digit()) {
        return Vec::new();
    }

    // 候选池：参数 → 量测 → 函数（无片段时不含量测）。
    let mut pool: Vec<CompletionItem> = Vec::new();
    for name in params {
        let name = name.trim();
        if !name.is_empty() {
            pool.push(CompletionItem {
                text: name.to_string(),
                detail: "工程参数".to_string(),
                kind: "param".to_string(),
            });
        }
    }
    if !fragment.is_empty() {
        for name in measurements {
            let name = name.trim();
            if !name.is_empty() {
                pool.push(CompletionItem {
                    text: name.to_string(),
                    detail: "量测变量".to_string(),
                    kind: "measurement".to_string(),
                });
            }
        }
    }
    for (name, detail) in BUILTIN_FUNCTIONS {
        pool.push(CompletionItem {
            text: name.to_string(),
            detail: detail.to_string(),
            kind: "function".to_string(),
        });
    }

    let frag_lower = fragment.to_lowercase();
    let mut prefix: Vec<CompletionItem> = Vec::new();
    let mut contains: Vec<CompletionItem> = Vec::new();
    for item in pool {
        if fragment.is_empty() {
            prefix.push(item);
            continue;
        }
        let text_lower = item.text.to_lowercase();
        if text_lower.starts_with(&frag_lower) {
            prefix.push(item);
        } else if text_lower.contains(&frag_lower) {
            contains.push(item);
        }
    }

    let mut out: Vec<CompletionItem> = Vec::new();
    for item in prefix.into_iter().chain(contains) {
        if out
            .iter()
            .any(|seen: &CompletionItem| seen.text.eq_ignore_ascii_case(&item.text))
        {
            continue;
        }
        out.push(item);
        if out.len() >= MAX_COMPLETIONS {
            break;
        }
    }
    out
}

/// 把光标前标识符片段替换为 `chosen`，返回 `(新文本, 新光标字节偏移)`。
/// 无片段时在光标处插入；光标后文本原样保留。`cursor` 钳制规则同
/// [`formula_completions`]。
pub fn apply_completion(input: &str, cursor: usize, chosen: &str) -> (String, usize) {
    let cursor = clamp_cursor(input, cursor);
    let start = fragment_start(input, cursor);
    let mut out = String::with_capacity(input.len() - (cursor - start) + chosen.len());
    out.push_str(&input[..start]);
    // beta.24 内置函数补全带左括号，避免只剩函数名被公式检查报
    // 未知变量/参数缺少（如 PRISMOID）
    let is_fn = BUILTIN_FUNCTIONS
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case(chosen));
    out.push_str(chosen);
    let added_paren = is_fn && !input[cursor..].starts_with('(');
    if added_paren {
        out.push('(');
    }
    out.push_str(&input[cursor..]);
    (out, start + chosen.len() + usize::from(added_paren))
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    fn texts(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|i| i.text.as_str()).collect()
    }

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn prefix_matches_builtin_case_insensitive() {
        let items = formula_completions("pri", 3, &[], &[]);
        assert_eq!(texts(&items), vec!["PRISMOID"]);
        assert_eq!(items[0].kind, "function");
        assert!(items[0].detail.contains("PRISMOID(a1,b1,a2,b2,h)"));
    }

    #[test]
    fn fragment_taken_from_cursor_not_whole_input() {
        // 光标在片段末尾、后面还有运算符与数字：只按 "PIPE" 匹配。
        let input = "2*PIPE+1";
        let items = formula_completions(input, 6, &[], &[]);
        assert_eq!(texts(&items), vec!["PIPE_INSU"]);
    }

    #[test]
    fn prefix_before_contains() {
        // "IN" 前缀：INT；包含：SIND/COSD?（无 IN? COSD 无）SIN、MIN、PIPE_INSU。
        let items = formula_completions("IN", 2, &[], &[]);
        let t = texts(&items);
        assert_eq!(t[0], "INT");
        for name in ["SIN", "MIN", "PIPE_INSU"] {
            assert!(t.contains(&name), "{name} 应在包含匹配中: {t:?}");
            assert!(t.iter().position(|x| *x == "INT") < t.iter().position(|x| *x == name));
        }
    }

    #[test]
    fn chinese_param_and_measurement_match() {
        let params = owned(&["墙厚", "墙高", "板厚"]);
        let meas = owned(&["墙长量测", "D01_M001"]);
        let items = formula_completions("墙", "墙".len(), &params, &meas);
        assert_eq!(texts(&items), vec!["墙厚", "墙高", "墙长量测"]);
        assert_eq!(items[0].kind, "param");
        assert_eq!(items[2].kind, "measurement");
    }

    #[test]
    fn measurement_id_with_digits_and_underscore() {
        let meas = owned(&["D01_M001", "D02_M002"]);
        let items = formula_completions("D01_M", 5, &[], &meas);
        assert_eq!(texts(&items), vec!["D01_M001"]);
    }

    #[test]
    fn empty_fragment_returns_params_then_functions_capped() {
        let params = owned(&["墙厚"]);
        let meas = owned(&["D01_M001"]);
        let items = formula_completions("2*", 2, &params, &meas);
        assert_eq!(items.len(), 12);
        assert_eq!(items[0].text, "墙厚");
        assert_eq!(items[1].text, "PI");
        // 无片段不含量测。
        assert!(!texts(&items).contains(&"D01_M001"));
    }

    #[test]
    fn dedup_and_cap() {
        // 参数与函数同名、参数重复：只保留一条（参数优先）。
        let params = owned(&["MAX", "max", "墙厚", "墙厚"]);
        let items = formula_completions("MA", 2, &params, &[]);
        assert_eq!(texts(&items), vec!["MAX"]);
        assert_eq!(items[0].kind, "param");
        // 上限 12：空片段 + 大量参数。
        let many: Vec<String> = (0..30).map(|i| format!("参数{i}")).collect();
        assert_eq!(formula_completions("", 0, &many, &[]).len(), 12);
    }

    #[test]
    fn pure_number_fragment_no_completions() {
        assert!(
            formula_completions("0.24", 4, &owned(&["墙厚"]), &owned(&["D01_M001"])).is_empty()
        );
    }

    #[test]
    fn cursor_clamped_to_char_boundary() {
        // cursor 落在 "墙" 的中间字节、以及越界：不 panic，按钳制后片段匹配。
        let input = "墙厚";
        let items = formula_completions(input, 1, &owned(&["墙厚"]), &[]);
        assert!(items.len() <= 12);
        let items = formula_completions(input, 999, &owned(&["墙厚"]), &[]);
        assert_eq!(texts(&items), vec!["墙厚"]);
    }

    #[test]
    fn apply_replaces_fragment_and_moves_cursor() {
        let (out, cur) = apply_completion("2*pri+1", 5, "PRISMOID");
        assert_eq!(out, "2*PRISMOID(+1");
        assert_eq!(cur, "2*PRISMOID(".len());

        // 中文片段。
        let input = "墙*2";
        let (out, cur) = apply_completion(input, "墙".len(), "墙厚");
        assert_eq!(out, "墙厚*2");
        assert_eq!(cur, "墙厚".len());
    }

    #[test]
    fn apply_without_fragment_inserts_at_cursor() {
        let (out, cur) = apply_completion("2*", 2, "MAX");
        assert_eq!(out, "2*MAX(");
        assert_eq!(cur, 6);
        // 越界光标钳制到末尾。
        let (out, cur) = apply_completion("2*", 999, "MAX");
        assert_eq!(out, "2*MAX(");
        assert_eq!(cur, 6);
    }

    #[test]
    fn tolerant_input_fullwidth_x_and_trailing_eq() {
        // beta.22：全角数字、x 乘号、尾等号、首等号自动转换
        for (raw, want) in [
            ("２x３＝", 6.0),
            ("2*3=", 6.0),
            ("=2X3", 6.0),
            ("（２＋３）x４", 20.0),
        ] {
            let ast = parse_formula(raw).unwrap().unwrap();
            assert_eq!(eval_expr(&ast, &HashMap::new()).unwrap(), want, "{raw}");
        }
        // 变量名含 x 不误转
        let mut vars = HashMap::new();
        vars.insert("x1".to_string(), 5.0);
        let ast = parse_formula("x1*2").unwrap().unwrap();
        assert_eq!(eval_expr(&ast, &vars).unwrap(), 10.0);
    }
}
