//! Zero-dependency `#[derive(JsonSerialize, JsonDeserialize)]` procedural macros.
//!
//! Parses Rust struct/enum token streams directly using `proc_macro` with zero
//! external crates (`syn`/`quote`/`proc-macro2` are not used).

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};
use std::iter::Peekable;

#[proc_macro_derive(JsonSerialize, attributes(json))]
pub fn derive_json_serialize(input: TokenStream) -> TokenStream {
    match expand_derive(input, true, false) {
        Ok(ts) => ts,
        Err(msg) => compile_error(&msg),
    }
}

#[proc_macro_derive(JsonDeserialize, attributes(json))]
pub fn derive_json_deserialize(input: TokenStream) -> TokenStream {
    match expand_derive(input, false, true) {
        Ok(ts) => ts,
        Err(msg) => compile_error(&msg),
    }
}

fn compile_error(msg: &str) -> TokenStream {
    let escaped = msg.replace('\\', "\\\\").replace('"', "\\\"");
    format!("compile_error!(\"{escaped}\");")
        .parse()
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameRule {
    CamelCase,
    SnakeCase,
    KebabCase,
    PascalCase,
    ScreamingSnakeCase,
    Lowercase,
    Uppercase,
}

impl RenameRule {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "camelCase" => Ok(Self::CamelCase),
            "snake_case" => Ok(Self::SnakeCase),
            "kebab-case" => Ok(Self::KebabCase),
            "PascalCase" => Ok(Self::PascalCase),
            "SCREAMING_SNAKE_CASE" => Ok(Self::ScreamingSnakeCase),
            "lowercase" => Ok(Self::Lowercase),
            "UPPERCASE" => Ok(Self::Uppercase),
            other => Err(format!("unsupported rename_all rule: {other}")),
        }
    }

    fn apply_field(self, name: &str) -> String {
        match self {
            Self::Lowercase => name.to_ascii_lowercase(),
            Self::Uppercase => name.to_ascii_uppercase(),
            Self::SnakeCase => to_snake(name),
            Self::ScreamingSnakeCase => to_snake(name).to_ascii_uppercase(),
            Self::KebabCase => to_snake(name).replace('_', "-"),
            Self::CamelCase => {
                let words = split_words(name);
                let mut out = String::new();
                for (i, w) in words.iter().enumerate() {
                    if i == 0 {
                        out.push_str(&w.to_ascii_lowercase());
                    } else {
                        push_cap(&mut out, w);
                    }
                }
                out
            }
            Self::PascalCase => {
                let words = split_words(name);
                let mut out = String::new();
                for w in &words {
                    push_cap(&mut out, w);
                }
                out
            }
        }
    }

    fn apply_variant(self, name: &str) -> String {
        self.apply_field(name)
    }
}

fn split_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' || c == '-' {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c.is_uppercase() && !cur.is_empty() {
            let prev_lower = i > 0 && chars[i - 1].is_lowercase();
            let next_lower = i + 1 < chars.len() && chars[i + 1].is_lowercase();
            if prev_lower || next_lower {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn to_snake(s: &str) -> String {
    split_words(s)
        .into_iter()
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("_")
}

fn push_cap(out: &mut String, word: &str) {
    let mut chars = word.chars();
    if let Some(first) = chars.next() {
        out.extend(first.to_uppercase());
        for c in chars {
            out.extend(c.to_lowercase());
        }
    }
}

#[derive(Clone, Default)]
struct ContainerAttrs {
    rename_all: Option<RenameRule>,
    rename_all_fields: Option<RenameRule>,
    deny_unknown_fields: bool,
    default_container: bool,
    transparent: bool,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    crate_path: Option<String>,
}

#[derive(Default)]
struct FieldAttrs {
    rename: Option<String>,
    aliases: Vec<String>,
    default: Option<Option<String>>, // None = not default, Some(None) = Default::default, Some(Some(fn)) = fn()
    skip_ser: bool,
    skip_de: bool,
    skip_ser_if: Option<String>,
    flatten: bool,
    serialize_with: Option<String>,
    deserialize_with: Option<String>,
}

#[derive(Default)]
struct VariantAttrs {
    rename: Option<String>,
    aliases: Vec<String>,
    skip_ser: bool,
    skip_de: bool,
    other: bool,
}

struct FieldDef {
    ident: Option<String>,
    ty: String,
    attrs: FieldAttrs,
}

enum Fields {
    Named(Vec<FieldDef>),
    Tuple(Vec<FieldDef>),
    Unit,
}

struct VariantDef {
    ident: String,
    fields: Fields,
    attrs: VariantAttrs,
}

struct GenericParam {
    raw: String,
    type_name: Option<String>,
    is_lifetime: bool,
}

struct ItemInput {
    ident: String,
    generics: Vec<GenericParam>,
    where_clause: Option<String>,
    container_attrs: ContainerAttrs,
    kind: ItemKind,
}

enum ItemKind {
    Struct(Fields),
    Enum(Vec<VariantDef>),
}

fn strip_raw_ident(s: &str) -> String {
    s.strip_prefix("r#").unwrap_or(s).to_string()
}

fn tokens_to_string(tokens: &[TokenTree]) -> String {
    let mut ts = TokenStream::new();
    ts.extend(tokens.iter().cloned());
    ts.to_string()
}

fn parse_string_literal(tt: &TokenTree) -> Result<String, String> {
    if let TokenTree::Literal(lit) = tt {
        let s = lit.to_string();
        if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
            let inner = &s[1..s.len() - 1];
            let mut out = String::new();
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    match chars.next() {
                        Some('n') => out.push('\n'),
                        Some('r') => out.push('\r'),
                        Some('t') => out.push('\t'),
                        Some('\\') => out.push('\\'),
                        Some('"') => out.push('"'),
                        Some('\'') => out.push('\''),
                        Some('0') => out.push('\0'),
                        Some(other) => {
                            out.push('\\');
                            out.push(other);
                        }
                        None => return Err("unterminated escape in string literal".into()),
                    }
                } else {
                    out.push(c);
                }
            }
            return Ok(out);
        }
    }
    Err(format!("expected string literal, found `{tt}`"))
}

fn parse_attr_items(group: &Group) -> Result<Vec<(String, Option<String>)>, String> {
    let tokens: Vec<TokenTree> = group.stream().into_iter().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if let TokenTree::Punct(p) = &tokens[i] {
            if p.as_char() == ',' {
                i += 1;
                continue;
            }
        }
        let key = match &tokens[i] {
            TokenTree::Ident(id) => id.to_string(),
            other => return Err(format!("expected attribute identifier, found `{other}`")),
        };
        i += 1;
        if i < tokens.len() {
            if let TokenTree::Punct(p) = &tokens[i] {
                if p.as_char() == '=' {
                    i += 1;
                    if i >= tokens.len() {
                        return Err(format!("expected value after `{key} =`"));
                    }
                    let val = parse_string_literal(&tokens[i])?;
                    i += 1;
                    out.push((key, Some(val)));
                    continue;
                }
            }
        }
        out.push((key, None));
    }
    Ok(out)
}

fn collect_json_attrs(attrs: &[Group]) -> Result<Vec<(String, Option<String>)>, String> {
    let mut out = Vec::new();
    for g in attrs {
        let items = parse_attr_items(g)?;
        out.extend(items);
    }
    Ok(out)
}

fn parse_container_attrs(groups: &[Group]) -> Result<ContainerAttrs, String> {
    let mut res = ContainerAttrs::default();
    for (k, v) in collect_json_attrs(groups)? {
        match (k.as_str(), v) {
            ("rename_all", Some(val)) => res.rename_all = Some(RenameRule::parse(&val)?),
            ("rename_all_fields", Some(val)) => res.rename_all_fields = Some(RenameRule::parse(&val)?),
            ("deny_unknown_fields", None) => res.deny_unknown_fields = true,
            ("default", None) => res.default_container = true,
            ("transparent", None) => res.transparent = true,
            ("tag", Some(val)) => res.tag = Some(val),
            ("content", Some(val)) => res.content = Some(val),
            ("untagged", None) => res.untagged = true,
            ("crate", Some(val)) => res.crate_path = Some(val),
            (other, _) => return Err(format!("unsupported container #[json({other})] attribute")),
        }
    }
    Ok(res)
}

fn parse_field_attrs(groups: &[Group]) -> Result<FieldAttrs, String> {
    let mut res = FieldAttrs::default();
    for (k, v) in collect_json_attrs(groups)? {
        match (k.as_str(), v) {
            ("rename", Some(val)) => res.rename = Some(val),
            ("alias", Some(val)) => res.aliases.push(val),
            ("default", None) => res.default = Some(None),
            ("default", Some(val)) => res.default = Some(Some(val)),
            ("skip", None) => {
                res.skip_ser = true;
                res.skip_de = true;
            }
            ("skip_serializing", None) => res.skip_ser = true,
            ("skip_deserializing", None) => res.skip_de = true,
            ("skip_serializing_if", Some(val)) => res.skip_ser_if = Some(val),
            ("flatten", None) => res.flatten = true,
            ("serialize_with", Some(val)) => res.serialize_with = Some(val),
            ("deserialize_with", Some(val)) => res.deserialize_with = Some(val),
            (other, _) => return Err(format!("unsupported field #[json({other})] attribute")),
        }
    }
    Ok(res)
}

fn parse_variant_attrs(groups: &[Group]) -> Result<VariantAttrs, String> {
    let mut res = VariantAttrs::default();
    for (k, v) in collect_json_attrs(groups)? {
        match (k.as_str(), v) {
            ("rename", Some(val)) => res.rename = Some(val),
            ("alias", Some(val)) => res.aliases.push(val),
            ("skip", None) => {
                res.skip_ser = true;
                res.skip_de = true;
            }
            ("skip_serializing", None) => res.skip_ser = true,
            ("skip_deserializing", None) => res.skip_de = true,
            ("other", None) => res.other = true,
            (other, _) => return Err(format!("unsupported variant #[json({other})] attribute")),
        }
    }
    Ok(res)
}

fn consume_attributes<I: Iterator<Item = TokenTree>>(
    iter: &mut Peekable<I>,
) -> Result<Vec<Group>, String> {
    let mut json_groups = Vec::new();
    while let Some(TokenTree::Punct(p)) = iter.peek() {
        if p.as_char() != '#' {
            break;
        }
        iter.next();
        match iter.next() {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Bracket => {
                let mut inner = g.stream().into_iter();
                if let Some(TokenTree::Ident(id)) = inner.next() {
                    if id.to_string() == "json" {
                        if let Some(TokenTree::Group(arg_group)) = inner.next() {
                            if arg_group.delimiter() == Delimiter::Parenthesis {
                                json_groups.push(arg_group);
                            }
                        }
                    }
                }
            }
            _ => return Err("malformed attribute".into()),
        }
    }
    Ok(json_groups)
}

fn skip_visibility<I: Iterator<Item = TokenTree>>(iter: &mut Peekable<I>) {
    if let Some(TokenTree::Ident(id)) = iter.peek() {
        if id.to_string() == "pub" {
            iter.next();
            if let Some(TokenTree::Group(g)) = iter.peek() {
                if g.delimiter() == Delimiter::Parenthesis {
                    iter.next();
                }
            }
        }
    }
}

fn parse_generics<I: Iterator<Item = TokenTree>>(
    iter: &mut Peekable<I>,
) -> Result<Vec<GenericParam>, String> {
    let mut params = Vec::new();
    let is_lt = matches!(iter.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '<');
    if !is_lt {
        return Ok(params);
    }
    iter.next();
    let mut depth = 1usize;
    let mut cur: Vec<TokenTree> = Vec::new();
    while let Some(tt) = iter.next() {
        match &tt {
            TokenTree::Punct(p) if p.as_char() == '<' => {
                depth += 1;
                cur.push(tt);
            }
            TokenTree::Punct(p) if p.as_char() == '>' => {
                depth -= 1;
                if depth == 0 {
                    if !cur.is_empty() {
                        params.push(classify_generic(&cur));
                    }
                    break;
                }
                cur.push(tt);
            }
            TokenTree::Punct(p) if p.as_char() == ',' && depth == 1 => {
                if !cur.is_empty() {
                    params.push(classify_generic(&cur));
                    cur.clear();
                }
            }
            _ => cur.push(tt),
        }
    }
    Ok(params)
}

fn classify_generic(tokens: &[TokenTree]) -> GenericParam {
    let raw = tokens_to_string(tokens);
    let is_lifetime = matches!(tokens.first(), Some(TokenTree::Punct(p)) if p.as_char() == '\'');
    let is_const = matches!(tokens.first(), Some(TokenTree::Ident(id)) if id.to_string() == "const");
    let type_name = if !is_lifetime && !is_const {
        if let Some(TokenTree::Ident(id)) = tokens.first() {
            Some(id.to_string())
        } else {
            None
        }
    } else {
        None
    };
    GenericParam {
        raw,
        type_name,
        is_lifetime,
    }
}

fn parse_where_clause<I: Iterator<Item = TokenTree>>(iter: &mut Peekable<I>) -> Option<String> {
    let is_where = matches!(iter.peek(), Some(TokenTree::Ident(id)) if id.to_string() == "where");
    if !is_where {
        return None;
    }
    iter.next();
    let mut toks = Vec::new();
    while let Some(tt) = iter.peek() {
        match tt {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => break,
            TokenTree::Punct(p) if p.as_char() == ';' => break,
            _ => toks.push(iter.next().unwrap()),
        }
    }
    Some(tokens_to_string(&toks))
}

fn parse_named_fields(group: &Group) -> Result<Vec<FieldDef>, String> {
    let mut iter = group.stream().into_iter().peekable();
    let mut fields = Vec::new();
    while iter.peek().is_some() {
        let attr_groups = consume_attributes(&mut iter)?;
        let attrs = parse_field_attrs(&attr_groups)?;
        skip_visibility(&mut iter);
        let ident = match iter.next() {
            Some(TokenTree::Ident(id)) => id.to_string(),
            Some(other) => return Err(format!("expected field name, found `{other}`")),
            None => break,
        };
        match iter.next() {
            Some(TokenTree::Punct(p)) if p.as_char() == ':' => {}
            other => return Err(format!("expected `:` after field `{ident}`, found {other:?}")),
        }
        let ty = collect_type_until_comma(&mut iter);
        fields.push(FieldDef {
            ident: Some(ident),
            ty,
            attrs,
        });
    }
    Ok(fields)
}

fn parse_tuple_fields(group: &Group) -> Result<Vec<FieldDef>, String> {
    let mut iter = group.stream().into_iter().peekable();
    let mut fields = Vec::new();
    while iter.peek().is_some() {
        let attr_groups = consume_attributes(&mut iter)?;
        let attrs = parse_field_attrs(&attr_groups)?;
        skip_visibility(&mut iter);
        let ty = collect_type_until_comma(&mut iter);
        if ty.is_empty() {
            break;
        }
        fields.push(FieldDef {
            ident: None,
            ty,
            attrs,
        });
    }
    Ok(fields)
}

fn collect_type_until_comma<I: Iterator<Item = TokenTree>>(iter: &mut Peekable<I>) -> String {
    let mut toks = Vec::new();
    let mut angle = 0usize;
    while let Some(tt) = iter.peek() {
        match tt {
            TokenTree::Punct(p) if p.as_char() == '<' => {
                angle += 1;
                toks.push(iter.next().unwrap());
            }
            TokenTree::Punct(p) if p.as_char() == '>' => {
                angle = angle.saturating_sub(1);
                toks.push(iter.next().unwrap());
            }
            TokenTree::Punct(p) if p.as_char() == ',' && angle == 0 => {
                iter.next();
                break;
            }
            _ => toks.push(iter.next().unwrap()),
        }
    }
    tokens_to_string(&toks)
}

fn parse_enum_variants(group: &Group) -> Result<Vec<VariantDef>, String> {
    let mut iter = group.stream().into_iter().peekable();
    let mut variants = Vec::new();
    while iter.peek().is_some() {
        let attr_groups = consume_attributes(&mut iter)?;
        let attrs = parse_variant_attrs(&attr_groups)?;
        let ident = match iter.next() {
            Some(TokenTree::Ident(id)) => id.to_string(),
            Some(other) => return Err(format!("expected variant name, found `{other}`")),
            None => break,
        };
        let fields = match iter.peek() {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                let g = match iter.next() {
                    Some(TokenTree::Group(g)) => g,
                    _ => unreachable!(),
                };
                Fields::Named(parse_named_fields(&g)?)
            }
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => {
                let g = match iter.next() {
                    Some(TokenTree::Group(g)) => g,
                    _ => unreachable!(),
                };
                Fields::Tuple(parse_tuple_fields(&g)?)
            }
            _ => Fields::Unit,
        };
        // Skip optional discriminant `= expr` and trailing `,`
        while let Some(tt) = iter.peek() {
            if let TokenTree::Punct(p) = tt {
                if p.as_char() == ',' {
                    iter.next();
                    break;
                }
            }
            iter.next();
        }
        variants.push(VariantDef {
            ident,
            fields,
            attrs,
        });
    }
    Ok(variants)
}

fn parse_input(input: TokenStream) -> Result<ItemInput, String> {
    let mut iter = input.into_iter().peekable();
    let attr_groups = consume_attributes(&mut iter)?;
    let container_attrs = parse_container_attrs(&attr_groups)?;
    skip_visibility(&mut iter);
    let kw = match iter.next() {
        Some(TokenTree::Ident(id)) => id.to_string(),
        other => return Err(format!("expected `struct` or `enum`, found {other:?}")),
    };
    let ident = match iter.next() {
        Some(TokenTree::Ident(id)) => id.to_string(),
        other => return Err(format!("expected item identifier, found {other:?}")),
    };
    let generics = parse_generics(&mut iter)?;
    let mut where_clause = parse_where_clause(&mut iter);

    let kind = match kw.as_str() {
        "struct" => match iter.next() {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                ItemKind::Struct(Fields::Named(parse_named_fields(&g)?))
            }
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => {
                let fields = parse_tuple_fields(&g)?;
                if where_clause.is_none() {
                    where_clause = parse_where_clause(&mut iter);
                }
                ItemKind::Struct(Fields::Tuple(fields))
            }
            Some(TokenTree::Punct(p)) if p.as_char() == ';' => ItemKind::Struct(Fields::Unit),
            other => return Err(format!("unexpected token in struct definition: {other:?}")),
        },
        "enum" => match iter.next() {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                ItemKind::Enum(parse_enum_variants(&g)?)
            }
            other => return Err(format!("expected enum body, found {other:?}")),
        },
        other => return Err(format!("JsonSerialize/JsonDeserialize only supports struct/enum, not `{other}`")),
    };

    Ok(ItemInput {
        ident,
        generics,
        where_clause,
        container_attrs,
        kind,
    })
}

fn generic_headers(item: &ItemInput, trait_bound: &str) -> (String, String, String) {
    if item.generics.is_empty() {
        let wc = item
            .where_clause
            .as_ref()
            .map(|w| format!(" where {w}"))
            .unwrap_or_default();
        return (String::new(), String::new(), wc);
    }
    let impl_params: Vec<String> = item.generics.iter().map(|g| g.raw.clone()).collect();
    let ty_args: Vec<String> = item
        .generics
        .iter()
        .map(|g| {
            if g.is_lifetime {
                g.raw.split(':').next().unwrap_or(&g.raw).trim().to_string()
            } else if let Some(name) = &g.type_name {
                name.clone()
            } else {
                // const N: usize -> N
                g.raw
                    .strip_prefix("const ")
                    .unwrap_or(&g.raw)
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string()
            }
        })
        .collect();
    let mut bounds: Vec<String> = item
        .generics
        .iter()
        .filter_map(|g| g.type_name.as_ref().map(|n| format!("{n}: {trait_bound}")))
        .collect();
    if let Some(w) = &item.where_clause {
        bounds.push(w.clone());
    }
    let wc = if bounds.is_empty() {
        String::new()
    } else {
        format!(" where {}", bounds.join(", "))
    };
    (
        format!("<{}>", impl_params.join(", ")),
        format!("<{}>", ty_args.join(", ")),
        wc,
    )
}

fn json_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn field_json_name(field: &FieldDef, rule: Option<RenameRule>) -> String {
    if let Some(r) = &field.attrs.rename {
        return r.clone();
    }
    let raw = strip_raw_ident(field.ident.as_deref().unwrap_or(""));
    match rule {
        Some(r) => r.apply_field(&raw),
        None => raw,
    }
}

fn variant_json_name(v: &VariantDef, rule: Option<RenameRule>) -> String {
    if let Some(r) = &v.attrs.rename {
        return r.clone();
    }
    let raw = strip_raw_ident(&v.ident);
    match rule {
        Some(r) => r.apply_variant(&raw),
        None => raw,
    }
}

fn expand_derive(input: TokenStream, do_ser: bool, do_de: bool) -> Result<TokenStream, String> {
    let item = parse_input(input)?;
    let krate = item
        .container_attrs
        .crate_path
        .clone()
        .unwrap_or_else(|| "::automater_json".to_string());
    let mut code = String::new();
    if do_ser {
        code.push_str(&expand_serialize(&item, &krate)?);
    }
    if do_de {
        code.push_str(&expand_deserialize(&item, &krate)?);
    }
    code.parse::<TokenStream>()
        .map_err(|e| format!("generated invalid tokens: {e:?}\n{code}"))
}

fn expand_serialize(item: &ItemInput, krate: &str) -> Result<String, String> {
    let (impl_gen, ty_gen, wc) = generic_headers(item, &format!("{krate}::JsonSerialize"));
    let ident = &item.ident;
    let body = match &item.kind {
        ItemKind::Struct(fields) => expand_ser_struct(fields, &item.container_attrs, krate)?,
        ItemKind::Enum(variants) => expand_ser_enum(variants, &item.container_attrs, krate)?,
    };
    Ok(format!(
        "impl{impl_gen} {krate}::JsonSerialize for {ident}{ty_gen}{wc} {{
            fn write_json(&self, __out: &mut ::std::string::String) -> {krate}::Result<()> {{
                {body}
            }}
        }}"
    ))
}

fn expand_ser_struct(
    fields: &Fields,
    attrs: &ContainerAttrs,
    krate: &str,
) -> Result<String, String> {
    match fields {
        Fields::Unit => Ok("__out.push_str(\"null\"); Ok(())".to_string()),
        Fields::Tuple(fs) => {
            if fs.len() == 1 && !fs[0].attrs.skip_ser {
                return Ok(format!(
                    "{krate}::JsonSerialize::write_json(&self.0, __out)"
                ));
            }
            let mut stmts = String::from("__out.push('['); let mut __first = true;\n");
            for (i, f) in fs.iter().enumerate() {
                if f.attrs.skip_ser {
                    continue;
                }
                stmts.push_str(&format!(
                    "if !__first {{ __out.push(','); }} __first = false;\n{krate}::JsonSerialize::write_json(&self.{i}, __out)?;\n"
                ));
            }
            stmts.push_str("__out.push(']'); Ok(())");
            Ok(stmts)
        }
        Fields::Named(fs) => {
            if attrs.transparent {
                if let Some(f) = fs.iter().find(|f| !f.attrs.skip_ser) {
                    let fname = f.ident.as_ref().unwrap();
                    return Ok(format!(
                        "{krate}::JsonSerialize::write_json(&self.{fname}, __out)"
                    ));
                }
            }
            let mut stmts = String::from("__out.push('{'); let mut __first = true;\n");
            for f in fs {
                if f.attrs.skip_ser {
                    continue;
                }
                let fname = f.ident.as_ref().unwrap();
                if f.attrs.flatten {
                    stmts.push_str(&format!(
                        "{{
                            let __v = {krate}::to_value(&self.{fname})?;
                            match __v {{
                                {krate}::Value::Object(__map) => {{
                                    for (__k, __val) in __map {{
                                        if !__first {{ __out.push(','); }}
                                        __first = false;
                                        {krate}::ser::write_json_str(&__k, __out);
                                        __out.push(':');
                                        {krate}::JsonSerialize::write_json(&__val, __out)?;
                                    }}
                                }}
                                {krate}::Value::Null => {{}}
                                _ => {{
                                    return ::core::result::Result::Err({krate}::Error::custom(\"flattened field must serialize to a JSON object\"));
                                }}
                            }}
                        }}\n"
                    ));
                    continue;
                }
                let jname = json_string_literal(&field_json_name(f, attrs.rename_all));
                let cond_open = if let Some(pred) = &f.attrs.skip_ser_if {
                    format!("if !({pred})(&self.{fname}) {{\n")
                } else {
                    String::from("{\n")
                };
                stmts.push_str(&cond_open);
                if let Some(ser_fn) = &f.attrs.serialize_with {
                    stmts.push_str(&format!(
                        "if !__first {{ __out.push(','); }} __first = false;\n{krate}::ser::write_json_str({jname}, __out); __out.push(':');\nlet __sv: {krate}::Value = ({ser_fn})(&self.{fname})?;\n{krate}::JsonSerialize::write_json(&__sv, __out)?;\n}}\n"
                    ));
                } else {
                    stmts.push_str(&format!(
                        "if !__first {{ __out.push(','); }} __first = false;\n{krate}::ser::write_json_str({jname}, __out); __out.push(':');\n{krate}::JsonSerialize::write_json(&self.{fname}, __out)?;\n}}\n"
                    ));
                }
            }
            stmts.push_str("__out.push('}'); Ok(())");
            Ok(stmts)
        }
    }
}

fn expand_ser_enum(
    variants: &[VariantDef],
    attrs: &ContainerAttrs,
    krate: &str,
) -> Result<String, String> {
    let mut arms = String::new();
    for v in variants {
        let vname = &v.ident;
        let jvname = json_string_literal(&variant_json_name(v, attrs.rename_all));
        if v.attrs.skip_ser {
            let pat = match &v.fields {
                Fields::Unit => format!("Self::{vname}"),
                Fields::Tuple(_) => format!("Self::{vname}(..)"),
                Fields::Named(_) => format!("Self::{vname} {{ .. }}"),
            };
            arms.push_str(&format!(
                "{pat} => return ::core::result::Result::Err({krate}::Error::custom(\"variant cannot be serialized\")),\n"
            ));
            continue;
        }
        if attrs.untagged {
            match &v.fields {
                Fields::Unit => {
                    arms.push_str(&format!("Self::{vname} => {{ __out.push_str(\"null\"); Ok(()) }}\n"));
                }
                Fields::Tuple(fs) => {
                    let bindings: Vec<String> = (0..fs.len()).map(|i| format!("__f{i}")).collect();
                    let pat = format!("Self::{vname}({})", bindings.join(", "));
                    if fs.len() == 1 {
                        arms.push_str(&format!(
                            "{pat} => {krate}::JsonSerialize::write_json(__f0, __out),\n"
                        ));
                    } else {
                        let mut body = String::from("__out.push('['); let mut __first = true;\n");
                        for (i, f) in fs.iter().enumerate() {
                            if f.attrs.skip_ser {
                                continue;
                            }
                            body.push_str(&format!(
                                "if !__first {{ __out.push(','); }} __first = false; {krate}::JsonSerialize::write_json(__f{i}, __out)?;\n"
                            ));
                        }
                        body.push_str("__out.push(']'); Ok(())");
                        arms.push_str(&format!("{pat} => {{ {body} }}\n"));
                    }
                }
                Fields::Named(fs) => {
                    let bindings: Vec<String> = fs.iter().map(|f| f.ident.clone().unwrap()).collect();
                    let pat = format!("Self::{vname} {{ {} }}", bindings.join(", "));
                    let body = ser_named_fields_body(fs, None, None, attrs.rename_all_fields, krate);
                    arms.push_str(&format!("{pat} => {{ {body} }}\n"));
                }
            }
            continue;
        }
        if let Some(tag_key) = &attrs.tag {
            let jtag = json_string_literal(tag_key);
            if let Some(content_key) = &attrs.content {
                // Adjacently tagged
                let jcontent = json_string_literal(content_key);
                match &v.fields {
                    Fields::Unit => {
                        arms.push_str(&format!(
                            "Self::{vname} => {{ __out.push('{{'); {krate}::ser::write_json_str({jtag}, __out); __out.push(':'); {krate}::ser::write_json_str({jvname}, __out); __out.push('}}'); Ok(()) }}\n"
                        ));
                    }
                    Fields::Tuple(fs) => {
                        let bindings: Vec<String> = (0..fs.len()).map(|i| format!("__f{i}")).collect();
                        let pat = format!("Self::{vname}({})", bindings.join(", "));
                        let mut body = format!(
                            "__out.push('{{'); {krate}::ser::write_json_str({jtag}, __out); __out.push(':'); {krate}::ser::write_json_str({jvname}, __out); __out.push(','); {krate}::ser::write_json_str({jcontent}, __out); __out.push(':');\n"
                        );
                        if fs.len() == 1 {
                            body.push_str(&format!("{krate}::JsonSerialize::write_json(__f0, __out)?;\n"));
                        } else {
                            body.push_str("__out.push('['); let mut __first = true;\n");
                            for (i, f) in fs.iter().enumerate() {
                                if f.attrs.skip_ser {
                                    continue;
                                }
                                body.push_str(&format!(
                                    "if !__first {{ __out.push(','); }} __first = false; {krate}::JsonSerialize::write_json(__f{i}, __out)?;\n"
                                ));
                            }
                            body.push_str("__out.push(']');\n");
                        }
                        body.push_str("__out.push('}'); Ok(())");
                        arms.push_str(&format!("{pat} => {{ {body} }}\n"));
                    }
                    Fields::Named(fs) => {
                        let bindings: Vec<String> = fs.iter().map(|f| f.ident.clone().unwrap()).collect();
                        let pat = format!("Self::{vname} {{ {} }}", bindings.join(", "));
                        let inner = ser_named_fields_body(fs, None, None, attrs.rename_all_fields, krate);
                        arms.push_str(&format!(
                            "{pat} => {{ __out.push('{{'); {krate}::ser::write_json_str({jtag}, __out); __out.push(':'); {krate}::ser::write_json_str({jvname}, __out); __out.push(','); {krate}::ser::write_json_str({jcontent}, __out); __out.push(':'); (|| -> {krate}::Result<()> {{ {inner} }})()?; __out.push('}}'); Ok(()) }}\n"
                        ));
                    }
                }
            } else {
                // Internally tagged
                match &v.fields {
                    Fields::Unit => {
                        arms.push_str(&format!(
                            "Self::{vname} => {{ __out.push('{{'); {krate}::ser::write_json_str({jtag}, __out); __out.push(':'); {krate}::ser::write_json_str({jvname}, __out); __out.push('}}'); Ok(()) }}\n"
                        ));
                    }
                    Fields::Named(fs) => {
                        let bindings: Vec<String> = fs.iter().map(|f| f.ident.clone().unwrap()).collect();
                        let pat = format!("Self::{vname} {{ {} }}", bindings.join(", "));
                        let body = ser_named_fields_body(
                            fs,
                            Some(&jtag),
                            Some(&jvname),
                            attrs.rename_all_fields,
                            krate,
                        );
                        arms.push_str(&format!("{pat} => {{ {body} }}\n"));
                    }
                    Fields::Tuple(fs) if fs.len() == 1 => {
                        arms.push_str(&format!(
                            "Self::{vname}(__inner) => {{
                                let __val = {krate}::to_value(__inner)?;
                                match __val {{
                                    {krate}::Value::Object(mut __map) => {{
                                        __out.push('{{');
                                        {krate}::ser::write_json_str({jtag}, __out);
                                        __out.push(':');
                                        {krate}::ser::write_json_str({jvname}, __out);
                                        for (__k, __v) in __map {{
                                            if __k == {jtag} {{ continue; }}
                                            __out.push(',');
                                            {krate}::ser::write_json_str(&__k, __out);
                                            __out.push(':');
                                            {krate}::JsonSerialize::write_json(&__v, __out)?;
                                        }}
                                        __out.push('}}');
                                        Ok(())
                                    }}
                                    _ => Err({krate}::Error::custom(\"internally tagged tuple variant must serialize to object\")),
                                }}
                            }}\n"
                        ));
                    }
                    Fields::Tuple(_) => {
                        return Err("internally tagged enums cannot serialize multi-field tuple variants".into());
                    }
                }
            }
            continue;
        }
        // Externally tagged (default)
        match &v.fields {
            Fields::Unit => {
                arms.push_str(&format!(
                    "Self::{vname} => {{ {krate}::ser::write_json_str({jvname}, __out); Ok(()) }}\n"
                ));
            }
            Fields::Tuple(fs) => {
                let bindings: Vec<String> = (0..fs.len()).map(|i| format!("__f{i}")).collect();
                let pat = format!("Self::{vname}({})", bindings.join(", "));
                let mut body = format!(
                    "__out.push('{{'); {krate}::ser::write_json_str({jvname}, __out); __out.push(':');\n"
                );
                if fs.len() == 1 {
                    body.push_str(&format!("{krate}::JsonSerialize::write_json(__f0, __out)?;\n"));
                } else {
                    body.push_str("__out.push('['); let mut __first = true;\n");
                    for (i, f) in fs.iter().enumerate() {
                        if f.attrs.skip_ser {
                            continue;
                        }
                        body.push_str(&format!(
                            "if !__first {{ __out.push(','); }} __first = false; {krate}::JsonSerialize::write_json(__f{i}, __out)?;\n"
                        ));
                    }
                    body.push_str("__out.push(']');\n");
                }
                body.push_str("__out.push('}'); Ok(())");
                arms.push_str(&format!("{pat} => {{ {body} }}\n"));
            }
            Fields::Named(fs) => {
                let bindings: Vec<String> = fs.iter().map(|f| f.ident.clone().unwrap()).collect();
                let pat = format!("Self::{vname} {{ {} }}", bindings.join(", "));
                let inner = ser_named_fields_body(fs, None, None, attrs.rename_all_fields, krate);
                arms.push_str(&format!(
                    "{pat} => {{ __out.push('{{'); {krate}::ser::write_json_str({jvname}, __out); __out.push(':'); (|| -> {krate}::Result<()> {{ {inner} }})()?; __out.push('}}'); Ok(()) }}\n"
                ));
            }
        }
    }
    Ok(format!("match self {{ {arms} }}"))
}

fn ser_named_fields_body(
    fs: &[FieldDef],
    tag_key_lit: Option<&str>,
    tag_val_lit: Option<&str>,
    rename_all: Option<RenameRule>,
    krate: &str,
) -> String {
    let mut stmts = String::from("__out.push('{'); let mut __first = true;\n");
    if let (Some(tk), Some(tv)) = (tag_key_lit, tag_val_lit) {
        stmts.push_str(&format!(
            "__first = false; {krate}::ser::write_json_str({tk}, __out); __out.push(':'); {krate}::ser::write_json_str({tv}, __out);\n"
        ));
    }
    for f in fs {
        if f.attrs.skip_ser {
            continue;
        }
        let fname = f.ident.as_ref().unwrap();
        if f.attrs.flatten {
            stmts.push_str(&format!(
                "{{
                    let __v = {krate}::to_value({fname})?;
                    match __v {{
                        {krate}::Value::Object(__map) => {{
                            for (__k, __val) in __map {{
                                if !__first {{ __out.push(','); }}
                                __first = false;
                                {krate}::ser::write_json_str(&__k, __out);
                                __out.push(':');
                                {krate}::JsonSerialize::write_json(&__val, __out)?;
                            }}
                        }}
                        {krate}::Value::Null => {{}}
                        _ => {{
                            return ::core::result::Result::Err({krate}::Error::custom(\"flattened field must serialize to a JSON object\"));
                        }}
                    }}
                }}\n"
            ));
            continue;
        }
        let jname = json_string_literal(&field_json_name(f, rename_all));
        let cond_open = if let Some(pred) = &f.attrs.skip_ser_if {
            format!("if !({pred})({fname}) {{\n")
        } else {
            String::from("{\n")
        };
        stmts.push_str(&cond_open);
        if let Some(ser_fn) = &f.attrs.serialize_with {
            stmts.push_str(&format!(
                "if !__first {{ __out.push(','); }} __first = false;\n{krate}::ser::write_json_str({jname}, __out); __out.push(':');\nlet __sv: {krate}::Value = ({ser_fn})({fname})?;\n{krate}::JsonSerialize::write_json(&__sv, __out)?;\n}}\n"
            ));
        } else {
            stmts.push_str(&format!(
                "if !__first {{ __out.push(','); }} __first = false;\n{krate}::ser::write_json_str({jname}, __out); __out.push(':');\n{krate}::JsonSerialize::write_json({fname}, __out)?;\n}}\n"
            ));
        }
    }
    stmts.push_str("__out.push('}'); Ok(())");
    stmts
}

fn expand_deserialize(item: &ItemInput, krate: &str) -> Result<String, String> {
    let (impl_gen, ty_gen, wc) = generic_headers(item, &format!("{krate}::JsonDeserialize"));
    let ident = &item.ident;
    let body = match &item.kind {
        ItemKind::Struct(fields) => {
            expand_de_struct(ident, fields, &item.container_attrs, krate)?
        }
        ItemKind::Enum(variants) => expand_de_enum(variants, &item.container_attrs, krate)?,
    };
    let known_keys_fn = match &item.kind {
        ItemKind::Struct(Fields::Named(fs)) if !item.container_attrs.transparent => {
            let mut key_stmts = String::new();
            for f in fs {
                if f.attrs.skip_de {
                    continue;
                }
                if f.attrs.flatten {
                    let ty = &f.ty;
                    key_stmts.push_str(&format!(
                        "if !<{ty} as {krate}::JsonDeserialize>::__json_collect_known_keys(__out) {{ return false; }}\n"
                    ));
                } else {
                    let primary = json_string_literal(&field_json_name(f, item.container_attrs.rename_all));
                    key_stmts.push_str(&format!("__out.push(::std::string::String::from({primary}));\n"));
                    for a in &f.attrs.aliases {
                        let al = json_string_literal(a);
                        key_stmts.push_str(&format!("__out.push(::std::string::String::from({al}));\n"));
                    }
                }
            }
            format!(
                "fn __json_collect_known_keys(__out: &mut ::std::vec::Vec<::std::string::String>) -> bool {{
                    {key_stmts}
                    true
                }}"
            )
        }
        _ => String::new(),
    };
    Ok(format!(
        "impl{impl_gen} {krate}::JsonDeserialize for {ident}{ty_gen}{wc} {{
            fn from_json_value(__value: &{krate}::Value) -> {krate}::Result<Self> {{
                {body}
            }}
            {known_keys_fn}
        }}"
    ))
}

fn expand_de_struct(
    ctor: &str,
    fields: &Fields,
    attrs: &ContainerAttrs,
    krate: &str,
) -> Result<String, String> {
    match fields {
        Fields::Unit => Ok(format!(
            "match __value {{
                {krate}::Value::Null => Ok({ctor}),
                _ => Err({krate}::Error::custom(\"expected null for unit struct\")),
            }}"
        )),
        Fields::Tuple(fs) => {
            if fs.len() == 1 && !fs[0].attrs.skip_de {
                let ty = &fs[0].ty;
                return Ok(format!(
                    "Ok({ctor}(<{ty} as {krate}::JsonDeserialize>::from_json_value(__value)?))"
                ));
            }
            let mut body = format!(
                "let __arr = __value.as_array().ok_or_else(|| {krate}::Error::custom(\"expected JSON array for tuple struct\"))?;\n"
            );
            let mut idx = 0usize;
            let mut args = Vec::new();
            for (i, f) in fs.iter().enumerate() {
                let ty = &f.ty;
                if f.attrs.skip_de {
                    args.push("::core::default::Default::default()".to_string());
                    continue;
                }
                body.push_str(&format!(
                    "let __f{i}: {ty} = if let Some(__el) = __arr.get({idx}) {{
                        <{ty} as {krate}::JsonDeserialize>::from_json_value(__el)?
                    }} else {{
                        return Err({krate}::Error::custom(\"missing tuple element\"));
                    }};\n"
                ));
                args.push(format!("__f{i}"));
                idx += 1;
            }
            body.push_str(&format!("Ok({ctor}({}))", args.join(", ")));
            Ok(body)
        }
        Fields::Named(fs) => {
            if attrs.transparent {
                if let Some(f) = fs.iter().find(|f| !f.attrs.skip_de) {
                    let fname = f.ident.as_ref().unwrap();
                    let ty = &f.ty;
                    return Ok(format!(
                        "Ok({ctor} {{ {fname}: <{ty} as {krate}::JsonDeserialize>::from_json_value(__value)? }})"
                    ));
                }
            }
            expand_de_named_fields(ctor, fs, attrs, krate, None)
        }
    }
}

fn is_option_type(ty: &str) -> bool {
    let compact: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("Option<")
        || compact.starts_with("::std::option::Option<")
        || compact.starts_with("std::option::Option<")
        || compact.starts_with("::core::option::Option<")
        || compact.starts_with("core::option::Option<")
}

fn expand_de_named_fields(
    ctor: &str,
    fs: &[FieldDef],
    attrs: &ContainerAttrs,
    krate: &str,
    skip_key_lit: Option<&str>,
) -> Result<String, String> {
    let mut body = format!(
        "let __obj = __value.as_object().ok_or_else(|| {krate}::Error::custom(\"expected JSON object\"))?;\n"
    );
    if attrs.default_container {
        body.push_str("let __container_default: Self = ::core::default::Default::default();\n");
    }
    let mut known_keys: Vec<String> = Vec::new();
    for f in fs {
        if f.attrs.skip_de || f.attrs.flatten {
            continue;
        }
        let primary = field_json_name(f, attrs.rename_all);
        known_keys.push(json_string_literal(&primary));
        for a in &f.attrs.aliases {
            known_keys.push(json_string_literal(a));
        }
    }
    let has_flatten = fs.iter().any(|f| !f.attrs.skip_de && f.attrs.flatten);
    if has_flatten {
        body.push_str(&format!("let mut __rest_map = __obj.clone();\n"));
        for k in &known_keys {
            body.push_str(&format!("__rest_map.remove({k});\n"));
        }
        if let Some(sk) = skip_key_lit {
            body.push_str(&format!("__rest_map.remove({sk});\n"));
        }
        body.push_str(&format!("let __rest_empty = __rest_map.is_empty();\nlet __rest_val = {krate}::Value::Object(__rest_map);\n"));
    }
    let mut inits = Vec::new();
    for f in fs {
        let fname = f.ident.as_ref().unwrap();
        let fvar = strip_raw_ident(fname);
        let ty = &f.ty;
        if f.attrs.skip_de {
            let def_expr = match &f.attrs.default {
                Some(Some(fn_path)) => format!("{fn_path}()"),
                _ => "::core::default::Default::default()".to_string(),
            };
            inits.push(format!("{fname}: {def_expr}"));
            continue;
        }
        if f.attrs.flatten {
            if is_option_type(ty) {
                body.push_str(&format!(
                    "let __field_{fvar}: {ty} = if __rest_empty {{ ::core::option::Option::None }} else {{ <{ty} as {krate}::JsonDeserialize>::from_json_value(&__rest_val)? }};\n"
                ));
            } else {
                body.push_str(&format!(
                    "let __field_{fvar}: {ty} = <{ty} as {krate}::JsonDeserialize>::from_json_value(&__rest_val)?;\n"
                ));
            }
            inits.push(format!("{fname}: __field_{fvar}"));
            continue;
        }
        let primary = field_json_name(f, attrs.rename_all);
        let mut names = vec![json_string_literal(&primary)];
        for a in &f.attrs.aliases {
            names.push(json_string_literal(a));
        }
        let lookup = names
            .iter()
            .map(|n| format!("__obj.get({n})"))
            .collect::<Vec<_>>()
            .join(".or_else(|| ");
        let close_parens = ")".repeat(names.len().saturating_sub(1));
        let missing_expr = if let Some(def) = &f.attrs.default {
            match def {
                Some(fn_path) => format!("{fn_path}()"),
                None => "::core::default::Default::default()".to_string(),
            }
        } else if attrs.default_container {
            format!("__container_default.{fname}")
        } else if f.attrs.deserialize_with.is_none() && is_option_type(ty) {
            "::core::option::Option::None".to_string()
        } else {
            format!(
                "return Err({krate}::Error::custom(concat!(\"missing field `\", {p}, \"`\")))",
                p = names[0]
            )
        };
        let parse_expr = if let Some(de_fn) = &f.attrs.deserialize_with {
            format!("({de_fn})(__v)?")
        } else {
            format!("<{ty} as {krate}::JsonDeserialize>::from_json_value(__v)?")
        };
        body.push_str(&format!(
            "let __field_{fvar}: {ty} = match {lookup}{close_parens} {{
                Some(__v) => {parse_expr},
                None => {missing_expr},
            }};\n"
        ));
        inits.push(format!("{fname}: __field_{fvar}"));
    }
    if attrs.deny_unknown_fields {
        if !has_flatten {
            let mut checks = known_keys
                .iter()
                .map(|k| format!("__k != {k}"))
                .collect::<Vec<_>>();
            if let Some(sk) = skip_key_lit {
                checks.push(format!("__k != {sk}"));
            }
            let cond = if checks.is_empty() {
                "true".to_string()
            } else {
                checks.join(" && ")
            };
            body.push_str(&format!(
                "for __k in __obj.keys() {{
                    if {cond} {{
                        return Err({krate}::Error::custom(format!(\"unknown field `{{__k}}`\")));
                    }}
                }}\n"
            ));
        } else {
            let mut collect = String::from(
                "let mut __allowed: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();\nlet mut __all_static = true;\n",
            );
            for k in &known_keys {
                collect.push_str(&format!("__allowed.push(::std::string::String::from({k}));\n"));
            }
            if let Some(sk) = skip_key_lit {
                collect.push_str(&format!("__allowed.push(::std::string::String::from({sk}));\n"));
            }
            for f in fs {
                if !f.attrs.skip_de && f.attrs.flatten {
                    let ty = &f.ty;
                    collect.push_str(&format!(
                        "__all_static &= <{ty} as {krate}::JsonDeserialize>::__json_collect_known_keys(&mut __allowed);\n"
                    ));
                }
            }
            body.push_str(&format!(
                "{collect}
                if __all_static {{
                    for __k in __obj.keys() {{
                        if !__allowed.iter().any(|__a| __a == __k) {{
                            return Err({krate}::Error::custom(format!(\"unknown field `{{__k}}`\")));
                        }}
                    }}
                }}\n"
            ));
        }
    }
    body.push_str(&format!("Ok({ctor} {{ {} }})", inits.join(", ")));
    Ok(body)
}

fn expand_de_enum(
    variants: &[VariantDef],
    attrs: &ContainerAttrs,
    krate: &str,
) -> Result<String, String> {
    if attrs.untagged {
        let mut code = String::new();
        for v in variants {
            if v.attrs.skip_de {
                continue;
            }
            let ctor = format!("Self::{}", v.ident);
            let try_arm = match &v.fields {
                Fields::Unit => format!(
                    "if __value.is_null() {{ return Ok({ctor}); }}\n"
                ),
                Fields::Tuple(fs) => {
                    let inner = expand_de_struct(&ctor, &Fields::Tuple(fs.clone_list()), attrs, krate)?;
                    format!(
                        "if let Ok(__ok) = (|| -> {krate}::Result<Self> {{ {inner} }})() {{ return Ok(__ok); }}\n"
                    )
                }
                Fields::Named(fs) => {
                    let inner = expand_de_named_fields(&ctor, fs, attrs, krate, None)?;
                    format!(
                        "if let Ok(__ok) = (|| -> {krate}::Result<Self> {{ {inner} }})() {{ return Ok(__ok); }}\n"
                    )
                }
            };
            code.push_str(&try_arm);
        }
        code.push_str(&format!(
            "Err({krate}::Error::custom(\"data did not match any untagged enum variant\"))"
        ));
        return Ok(code);
    }

    if let Some(tag_key) = &attrs.tag {
        let jtag = json_string_literal(tag_key);
        let mut code = format!(
            "let __obj = __value.as_object().ok_or_else(|| {krate}::Error::custom(\"expected JSON object for tagged enum\"))?;
            let __tag_val = __obj.get({jtag}).and_then(|v| v.as_str()).ok_or_else(|| {krate}::Error::custom(\"missing or non-string enum tag\"))?;\n"
        );
        let mut match_arms = String::new();
        let mut other_arm: Option<String> = None;
        for v in variants {
            if v.attrs.skip_de {
                continue;
            }
            let ctor = format!("Self::{}", v.ident);
            if v.attrs.other {
                if matches!(v.fields, Fields::Unit) {
                    other_arm = Some(format!("_ => Ok({ctor}),\n"));
                    continue;
                }
            }
            let mut pat_lits = vec![json_string_literal(&variant_json_name(v, attrs.rename_all))];
            for a in &v.attrs.aliases {
                pat_lits.push(json_string_literal(a));
            }
            let pat = pat_lits.join(" | ");
            let arm_body = if let Some(content_key) = &attrs.content {
                let jcontent = json_string_literal(content_key);
                let deny_outer_unit = if attrs.deny_unknown_fields {
                    format!(
                        "for __k in __obj.keys() {{ if __k != {jtag} {{ return Err({krate}::Error::custom(format!(\"unknown field `{{__k}}`\"))); }} }} "
                    )
                } else {
                    String::new()
                };
                let deny_outer_payload = if attrs.deny_unknown_fields {
                    format!(
                        "for __k in __obj.keys() {{ if __k != {jtag} && __k != {jcontent} {{ return Err({krate}::Error::custom(format!(\"unknown field `{{__k}}`\"))); }} }} "
                    )
                } else {
                    String::new()
                };
                match &v.fields {
                    Fields::Unit => format!("{{ {deny_outer_unit}Ok({ctor}) }}"),
                    Fields::Tuple(fs) => {
                        let inner = expand_de_struct(&ctor, &Fields::Tuple(fs.clone_list()), attrs, krate)?;
                        format!(
                            "{{ {deny_outer_payload}let __value = __obj.get({jcontent}).ok_or_else(|| {krate}::Error::custom(\"missing enum content field\"))?; {inner} }}"
                        )
                    }
                    Fields::Named(fs) => {
                        let mut vattrs = attrs.clone();
                        vattrs.rename_all = attrs.rename_all_fields;
                        let inner = expand_de_named_fields(&ctor, fs, &vattrs, krate, None)?;
                        format!(
                            "{{ {deny_outer_payload}let __value = __obj.get({jcontent}).ok_or_else(|| {krate}::Error::custom(\"missing enum content field\"))?; {inner} }}"
                        )
                    }
                }
            } else {
                match &v.fields {
                    Fields::Unit => {
                        if attrs.deny_unknown_fields {
                            format!(
                                "{{ for __k in __obj.keys() {{ if __k != {jtag} {{ return Err({krate}::Error::custom(format!(\"unknown field `{{__k}}`\"))); }} }} Ok({ctor}) }}"
                            )
                        } else {
                            format!("Ok({ctor})")
                        }
                    }
                    Fields::Named(fs) => {
                        let mut vattrs = attrs.clone();
                        vattrs.rename_all = attrs.rename_all_fields;
                        expand_de_named_fields(&ctor, fs, &vattrs, krate, Some(&jtag))?
                    }
                    Fields::Tuple(fs) if fs.len() == 1 => {
                        let ty = &fs[0].ty;
                        format!(
                            "{{ let mut __stripped = __obj.clone(); __stripped.remove({jtag}); let __stripped_val = {krate}::Value::Object(__stripped); Ok({ctor}(<{ty} as {krate}::JsonDeserialize>::from_json_value(&__stripped_val)?)) }}"
                        )
                    }
                    Fields::Tuple(_) => {
                        return Err("internally tagged enums cannot deserialize multi-field tuple variants".into());
                    }
                }
            };
            match_arms.push_str(&format!("{pat} => {{ {arm_body} }}\n"));
        }
        if let Some(oa) = other_arm {
            match_arms.push_str(&oa);
        } else {
            match_arms.push_str(&format!(
                "other => Err({krate}::Error::custom(format!(\"unknown enum variant `{{other}}`\"))),\n"
            ));
        }
        code.push_str(&format!("match __tag_val {{ {match_arms} }}"));
        return Ok(code);
    }

    // Externally tagged
    let mut unit_arms = String::new();
    let mut obj_arms = String::new();
    let mut other_unit = None;
    for v in variants {
        if v.attrs.skip_de {
            continue;
        }
        let ctor = format!("Self::{}", v.ident);
        if v.attrs.other && matches!(v.fields, Fields::Unit) {
            other_unit = Some(format!("_ => Ok({ctor}),\n"));
            continue;
        }
        let mut pat_lits = vec![json_string_literal(&variant_json_name(v, attrs.rename_all))];
        for a in &v.attrs.aliases {
            pat_lits.push(json_string_literal(a));
        }
        let pat = pat_lits.join(" | ");
        match &v.fields {
            Fields::Unit => {
                unit_arms.push_str(&format!("{pat} => Ok({ctor}),\n"));
            }
            Fields::Tuple(fs) => {
                let inner = expand_de_struct(&ctor, &Fields::Tuple(fs.clone_list()), attrs, krate)?;
                obj_arms.push_str(&format!("{pat} => {{ let __value = __inner; {inner} }}\n"));
            }
            Fields::Named(fs) => {
                let mut vattrs = attrs.clone();
                vattrs.rename_all = attrs.rename_all_fields;
                let inner = expand_de_named_fields(&ctor, fs, &vattrs, krate, None)?;
                obj_arms.push_str(&format!("{pat} => {{ let __value = __inner; {inner} }}\n"));
            }
        }
    }
    let unit_fallback = other_unit.unwrap_or_else(|| {
        format!("other => Err({krate}::Error::custom(format!(\"unknown enum variant `{{other}}`\"))),\n")
    });
    Ok(format!(
        "match __value {{
            {krate}::Value::String(__s) => match __s.as_str() {{
                {unit_arms}
                {unit_fallback}
            }},
            {krate}::Value::Object(__obj) if __obj.len() == 1 => {{
                let (__k, __inner) = __obj.iter().next().unwrap();
                match __k.as_str() {{
                    {obj_arms}
                    other => Err({krate}::Error::custom(format!(\"unknown enum variant `{{other}}`\"))),
                }}
            }},
            _ => Err({krate}::Error::custom(\"expected string or single-entry object for enum\")),
        }}"
    ))
}

trait CloneFields {
    fn clone_list(&self) -> Vec<FieldDef>;
}

impl CloneFields for Vec<FieldDef> {
    fn clone_list(&self) -> Vec<FieldDef> {
        self.iter()
            .map(|f| FieldDef {
                ident: f.ident.clone(),
                ty: f.ty.clone(),
                attrs: FieldAttrs {
                    rename: f.attrs.rename.clone(),
                    aliases: f.attrs.aliases.clone(),
                    default: f.attrs.default.clone(),
                    skip_ser: f.attrs.skip_ser,
                    skip_de: f.attrs.skip_de,
                    skip_ser_if: f.attrs.skip_ser_if.clone(),
                    flatten: f.attrs.flatten,
                    serialize_with: f.attrs.serialize_with.clone(),
                    deserialize_with: f.attrs.deserialize_with.clone(),
                },
            })
            .collect()
    }
}

// Keep unused imports silent if any span helpers aren't needed
#[allow(dead_code)]
fn _keep_types(_: Ident, _: Literal, _: Punct, _: Spacing, _: Span) {}
