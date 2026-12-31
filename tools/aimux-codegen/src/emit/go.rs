//! Go DTOs and their JSON codecs, generated solely from the normalized model.
use super::Emitter;
use crate::model::{Codec, Field, Kind, Model, Result, Ty, escape};
use std::{collections::BTreeMap, fmt::Write, path::PathBuf};

pub struct Go;

fn ident(value: &str) -> String {
    let mut result = value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|part| part[..1].to_ascii_uppercase() + &part[1..])
        .collect::<String>();
    if result.starts_with(|c: char| c.is_ascii_digit()) {
        result.insert(0, 'V');
    }
    for (word, initialism) in [
        ("Id", "ID"),
        ("Url", "URL"),
        ("Api", "API"),
        ("Abi", "ABI"),
        ("Json", "JSON"),
        ("Http", "HTTP"),
    ] {
        if result.ends_with(word) {
            result.replace_range(result.len() - word.len().., initialism);
        } else if result.starts_with(word)
            && result[word.len()..].starts_with(|c: char| c.is_ascii_uppercase())
        {
            result.replace_range(..word.len(), initialism);
        }
    }
    result
}

fn ty(value: &Ty) -> String {
    match value {
        Ty::Ref(name) => ident(name),
        Ty::String | Ty::Literal(_) => "string".into(),
        Ty::Bool => "bool".into(),
        Ty::Int {
            unsigned: true,
            bits: 8,
        } => "Uint8Number".into(),
        Ty::Int { unsigned, bits } => format!("{}int{bits}", if *unsigned { "u" } else { "" }),
        Ty::Float => "float64".into(),
        Ty::Array(inner) => format!("[]{}", ty(inner)),
        Ty::Map(inner) => format!("map[string]{}", ty(inner)),
        Ty::Json => "json.RawMessage".into(),
        Ty::Nullable(inner) => format!("*{}", ty(inner)),
        Ty::Codec(Codec::U64String, _) => "Uint64String".into(),
        Ty::Codec(_, inner) => ty(inner),
    }
}

fn presence_inner(value: &Ty) -> Option<&Ty> {
    match value {
        Ty::Codec(Codec::Presence, inner) => Some(inner),
        Ty::Nullable(inner) | Ty::Codec(_, inner) => presence_inner(inner),
        _ => None,
    }
}

fn shape<'a>(value: &'a Ty, model: &'a Model) -> Result<&'a Ty> {
    Ok(match value {
        Ty::Ref(name) => match kind(name, model)? {
            Kind::Alias(inner) => shape(inner, model)?,
            _ => value,
        },
        Ty::Codec(_, inner) => shape(inner, model)?,
        _ => value,
    })
}

fn field_ty(field: &Field, model: &Model) -> Result<String> {
    if let Some(inner) = presence_inner(&field.ty) {
        return Ok(format!("Field[{}]", ty(inner)));
    }
    if field.required {
        return Ok(ty(&field.ty));
    }
    let mut value = &field.ty;
    while let Ty::Nullable(inner) = shape(value, model)? {
        value = inner;
    }
    Ok(match shape(value, model)? {
        Ty::Array(_) | Ty::Map(_) => ty(value),
        _ => format!("*{}", ty(value)),
    })
}

fn docs(out: &mut String, doc: Option<&str>, indent: &str) {
    for line in doc.unwrap_or("").replace("``", "“").lines() {
        let space = if line.is_empty() { "" } else { " " };
        writeln!(out, "{indent}//{space}{line}").unwrap();
    }
}

fn structure(
    out: &mut String,
    name: &str,
    fields: &[Field],
    closed: bool,
    extra_key: Option<&str>,
    model: &Model,
) -> Result<()> {
    let write_closed_check = |out: &mut String| {
        let mut allowed: Vec<String> = fields
            .iter()
            .map(|f| format!("{:?}", f.json_name))
            .collect();
        if let Some(extra) = extra_key {
            allowed.push(format!("{extra:?}"));
        }
        writeln!(
            out,
            "\tvar raw map[string]json.RawMessage\n\tif err := json.Unmarshal(data, &raw); err != nil {{\n\t\treturn err\n\t}}\n\tif raw == nil {{\n\t\treturn fmt.Errorf(\"expected object for {name}, got null\")\n\t}}"
        )
        .unwrap();
        if allowed.is_empty() {
            writeln!(
                out,
                "\tif len(raw) > 0 {{\n\t\treturn fmt.Errorf(\"unknown field in {name}\")\n\t}}"
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "\tfor key := range raw {{\n\t\tswitch key {{\n\t\tcase {}:\n\t\tdefault:\n\t\t\treturn fmt.Errorf(\"unknown field %q in {name}\", key)\n\t\t}}\n\t}}",
                allowed.join(", ")
            )
            .unwrap();
        }
        let required: Vec<(String, bool)> = fields
            .iter()
            .filter(|f| f.required)
            .map(|f| {
                let nullable = matches!(
                    shape(&f.ty, model).unwrap_or(&f.ty),
                    Ty::Nullable(_) | Ty::Json
                );
                (format!("{:?}", f.json_name), nullable)
            })
            .collect();
        let required_all: Vec<&str> = required.iter().map(|(k, _)| k.as_str()).collect();
        if !required_all.is_empty() {
            writeln!(
                out,
                "\tfor _, req := range []string{{{}}} {{\n\t\tif _, ok := raw[req]; !ok {{\n\t\t\treturn fmt.Errorf(\"missing required field %q in {name}\", req)\n\t\t}}\n\t}}",
                required_all.join(", ")
            )
            .unwrap();
        }
        let non_null_required: Vec<&str> = required
            .iter()
            .filter(|(_, nullable)| !nullable)
            .map(|(k, _)| k.as_str())
            .collect();
        if !non_null_required.is_empty() {
            writeln!(
                out,
                "\tfor _, req := range []string{{{}}} {{\n\t\tif bytes.Equal(bytes.TrimSpace(raw[req]), []byte(\"null\")) {{\n\t\t\treturn fmt.Errorf(\"required field %q in {name} must not be null\", req)\n\t\t}}\n\t}}",
                non_null_required.join(", ")
            )
            .unwrap();
        }
    };
    if fields.is_empty() {
        writeln!(out, "type {name} struct{{}}\n").unwrap();
        if closed {
            writeln!(out, "func (v *{name}) UnmarshalJSON(data []byte) error {{").unwrap();
            write_closed_check(out);
            out.push_str("\treturn nil\n}\n\n");
        }
        return Ok(());
    }
    writeln!(out, "type {name} struct {{").unwrap();
    for group in fields.chunk_by(|_, right| right.doc.is_none()) {
        let rows: Vec<_> = group
            .iter()
            .map(|f| {
                Ok((
                    if name == "GenerateTextResult" && f.json_name == "output" {
                        "OutputValue".into()
                    } else {
                        ident(&f.json_name)
                    },
                    field_ty(f, model).map_err(|e| {
                        format!("{name} #/properties/{}: {e}", escape(&f.json_name))
                    })?,
                ))
            })
            .collect::<Result<_>>()?;
        let names = rows
            .iter()
            .map(|r| r.0.len())
            .max()
            .ok_or_else(|| format!("{name} #/properties: empty field group"))?;
        let types = rows
            .iter()
            .map(|r| r.1.len())
            .max()
            .ok_or_else(|| format!("{name} #/properties: empty field group"))?;
        docs(out, group[0].doc.as_deref(), "\t");
        for (field, (id, ty)) in group.iter().zip(rows) {
            let omit = if field.required { "" } else { ",omitzero" };
            writeln!(
                out,
                "\t{id:names$} {ty:types$} `json:\"{}{omit}\"`",
                field.json_name
            )
            .unwrap();
        }
    }
    out.push_str("}\n\n");
    if name == "GenerateTextResult" {
        out.push_str(include_str!("text_result/go.inc"));
        out.push('\n');
    } else if closed {
        writeln!(out, "func (v *{name}) UnmarshalJSON(data []byte) error {{").unwrap();
        write_closed_check(out);
        writeln!(
            out,
            "\ttype alias {name}\n\tvar tmp alias\n\tif err := json.Unmarshal(data, &tmp); err != nil {{\n\t\treturn err\n\t}}\n\t*v = {name}(tmp)\n\treturn nil\n}}\n"
        )
        .unwrap();
    }
    Ok(())
}

fn kind<'a>(name: &str, model: &'a Model) -> Result<&'a Kind> {
    model
        .types
        .iter()
        .find(|t| t.name == name)
        .map(|t| &t.kind)
        .ok_or_else(|| format!("{name} #/$ref: unresolved type"))
}

/// Returns the secondary discriminators for flattened variants with the same outer tag.
fn literals(fields: &[Field]) -> BTreeMap<&str, &str> {
    fields
        .iter()
        .filter_map(|field| {
            if let Ty::Literal(value) = &field.ty {
                Some((field.json_name.as_str(), value.as_str()))
            } else {
                None
            }
        })
        .collect()
}

impl Emitter for Go {
    fn owned(&self) -> &'static [&'static str] {
        &["bindings/go/types_gen.go"]
    }

    fn files(&self, model: &Model) -> Result<Vec<(PathBuf, String)>> {
        let mut out = String::from(HELPERS);
        for named in &model.types {
            let name = ident(&named.name);
            docs(&mut out, named.doc.as_deref(), "");
            match &named.kind {
                Kind::Struct { fields, closed } => structure(
                    &mut out,
                    &name,
                    fields,
                    *closed && named.name != "ErrorEnvelope",
                    None,
                    model,
                )?,
                Kind::Alias(value) => {
                    writeln!(out, "type {name} = {}\n", ty(value)).unwrap();
                }
                Kind::StringEnum(values) => {
                    writeln!(out, "type {name} string\n\nconst (").unwrap();
                    let ids: Vec<_> = values
                        .iter()
                        .map(|v| format!("{name}{}", ident(if v.is_empty() { "Empty" } else { v })))
                        .collect();
                    let width = ids.iter().map(String::len).max().unwrap_or(0);
                    for (value, id) in values.iter().zip(&ids) {
                        writeln!(out, "\t{id:width$} {name} = {value:?}").unwrap();
                    }
                    out.push_str(")\n\n");
                    writeln!(
                        out,
                        "func (v *{name}) UnmarshalJSON(data []byte) error {{\n\tvar s string\n\tif err := json.Unmarshal(data, &s); err != nil {{\n\t\treturn err\n\t}}\n\tswitch {name}(s) {{\n\tcase {}:\n\t\t*v = {name}(s)\n\t\treturn nil\n\tdefault:\n\t\treturn fmt.Errorf(\"invalid {name}: %q\", s)\n\t}}\n}}\n",
                        ids.join(", ")
                    )
                    .unwrap();
                }
                Kind::Tagged { tag, variants } => {
                    union(&mut out, &name);
                    writeln!(out, "func (v *{name}) UnmarshalJSON(data []byte) error {{\n\tvar tag struct {{\n\t\t{} string `json:{tag:?}`\n\t}}\n\tif err := json.Unmarshal(data, &tag); err != nil {{\n\t\treturn err\n\t}}\n\tswitch tag.{} {{", ident(tag), ident(tag)).unwrap();
                    let mut groups = BTreeMap::<_, Vec<_>>::new();
                    for variant in variants {
                        groups.entry(&variant.tag_value).or_default().push(variant);
                    }
                    for (value, variants) in groups {
                        writeln!(out, "\tcase {value:?}:").unwrap();
                        let keys: BTreeMap<_, _> =
                            variants.iter().flat_map(|v| literals(&v.fields)).collect();
                        if !keys.is_empty() {
                            out.push_str("\t\tvar subtag struct {\n");
                            let width =
                                keys.keys().map(|k| ident(k).len()).max().ok_or_else(|| {
                                    format!("{name} #/oneOf: missing discriminator")
                                })?;
                            for key in keys.keys() {
                                let id = ident(key);
                                writeln!(out, "\t\t\t{id:width$} string `json:{key:?}`").unwrap();
                            }
                            out.push_str("\t\t}\n\t\tif err := json.Unmarshal(data, &subtag); err != nil {\n\t\t\treturn err\n\t\t}\n");
                        }
                        for variant in variants {
                            let vn = format!("{name}Variant{}", ident(&variant.name));
                            let condition = literals(&variant.fields)
                                .iter()
                                .map(|(k, v)| format!("subtag.{} == {v:?}", ident(k)))
                                .collect::<Vec<_>>()
                                .join(" && ");
                            let indent = if condition.is_empty() {
                                "\t\t"
                            } else {
                                "\t\t\t"
                            };
                            if !condition.is_empty() {
                                writeln!(out, "\t\tif {condition} {{").unwrap();
                            }
                            writeln!(out, "{indent}var next {vn}\n{indent}if err := json.Unmarshal(data, &next); err != nil {{\n{indent}\treturn err\n{indent}}}\n{indent}v.Value = next\n{indent}return nil").unwrap();
                            if !condition.is_empty() {
                                out.push_str("\t\t}\n");
                            }
                        }
                        if !keys.is_empty() {
                            writeln!(
                                out,
                                "\t\treturn fmt.Errorf(\"{name}: unknown tag %+v\", subtag)"
                            )
                            .unwrap();
                        }
                    }
                    writeln!(
                        out,
                        "\t}}\n\treturn fmt.Errorf(\"{name}: unknown {tag} tag %q\", tag.{})\n}}\n",
                        ident(tag)
                    )
                    .unwrap();
                    for variant in variants {
                        let vn = format!("{name}Variant{}", ident(&variant.name));
                        structure(
                            &mut out,
                            &vn,
                            &variant.fields,
                            variant.closed,
                            Some(tag.as_str()),
                            model,
                        )?;
                        writeln!(out, "func ({vn}) is{name}() {{}}\n\nfunc (v {vn}) MarshalJSON() ([]byte, error) {{\n\ttype plain {vn}\n\treturn json.Marshal(struct {{\n\t\t{} string `json:{tag:?}`\n\t\tplain\n\t}}{{{}: {:?}, plain: plain(v)}})\n}}\n", ident(tag), ident(tag), variant.tag_value).unwrap();
                    }
                }
                Kind::Untagged(branches) => {
                    union(&mut out, &name);
                    writeln!(
                        out,
                        "func (v *{name}) UnmarshalJSON(data []byte) error {{\n\tvar err error"
                    )
                    .unwrap();
                    for branch in branches {
                        let branch_name = ident(&branch.name);
                        let branch = &branch.ty;
                        let mut required = String::new();
                        if let Ty::Ref(reference) = branch
                            && let Kind::Struct { fields, .. } = kind(reference, model)?
                        {
                            for field in fields.iter().filter(|f| f.required) {
                                write!(required, ", {:?}", field.json_name).unwrap();
                            }
                        }
                        let nullable = matches!(shape(branch, model)?, Ty::Nullable(_) | Ty::Json);
                        writeln!(out, "\t{{\n\t\tvar next {}\n\t\tif err = decodeUnionBranch(data, &next, {nullable}{required}); err == nil {{\n\t\t\tv.Value = {name}Branch{branch_name}{{Value: next}}\n\t\t\treturn nil\n\t\t}}\n\t}}", ty(branch)).unwrap();
                    }
                    out.push_str("\treturn err\n}\n\n");
                    for branch in branches {
                        let branch_name = ident(&branch.name);
                        let branch = &branch.ty;
                        writeln!(out, "type {name}Branch{branch_name} struct{{ Value {} }}\n\nfunc ({name}Branch{branch_name}) is{name}() {{}}\n\nfunc (v {name}Branch{branch_name}) MarshalJSON() ([]byte, error) {{\n\treturn json.Marshal(v.Value)\n}}\n", ty(branch)).unwrap();
                    }
                }
            }
        }
        out.push_str("// NewDTO returns an empty generated DTO for contract-vector decoding.\nfunc NewDTO(name string) (any, error) {\n\tswitch name {\n");
        for named in &model.types {
            writeln!(
                out,
                "\tcase {:?}:\n\t\treturn new({}), nil",
                named.name,
                ident(&named.name)
            )
            .unwrap();
        }
        out.push_str("\t}\n\treturn nil, fmt.Errorf(\"unknown DTO %q\", name)\n}\n");
        Ok(vec![("bindings/go/types_gen.go".into(), out)])
    }
}

fn union(out: &mut String, name: &str) {
    writeln!(out, "type {name}Variant interface{{ is{name}() }}\ntype {name} struct {{\n\tValue {name}Variant\n}}\n\nfunc (v {name}) MarshalJSON() ([]byte, error) {{\n\treturn json.Marshal(v.Value)\n}}\n").unwrap();
}

const HELPERS: &str = r#"// Code generated by aimux-codegen. DO NOT EDIT.
package aimux

import (
	"bytes"
	"encoding/json"
	"fmt"
	"reflect"
	"strconv"
)

// Field distinguishes an absent key, explicit null, and a typed value.
// Set Present when constructing a value; Null takes precedence over Value.
type Field[T any] struct {
	Value   T
	Present bool
	Null    bool
}

func (v Field[T]) IsZero() bool { return !v.Present }

func (v *Field[T]) UnmarshalJSON(data []byte) error {
	v.Present = true
	v.Null = bytes.Equal(bytes.TrimSpace(data), []byte("null"))
	if v.Null {
		return nil
	}
	return json.Unmarshal(data, &v.Value)
}

func (v Field[T]) MarshalJSON() ([]byte, error) {
	if !v.Present || v.Null {
		return []byte("null"), nil
	}
	return json.Marshal(v.Value)
}

// Uint8Number keeps byte arrays as JSON arrays rather than base64 strings.
type Uint8Number uint8

func (v Uint8Number) MarshalJSON() ([]byte, error) { return json.Marshal(uint64(v)) }

// Uint64String is an unsigned integer encoded as a canonical decimal string.
type Uint64String uint64

func (v Uint64String) MarshalJSON() ([]byte, error) {
	return json.Marshal(strconv.FormatUint(uint64(v), 10))
}

func (v *Uint64String) UnmarshalJSON(data []byte) error {
	var text string
	if err := json.Unmarshal(data, &text); err != nil {
		return err
	}
	next, err := strconv.ParseUint(text, 10, 64)
	if err != nil {
		return err
	}
	if strconv.FormatUint(next, 10) != text {
		return &strconv.NumError{Func: "ParseUint", Num: text, Err: strconv.ErrSyntax}
	}
	*v = Uint64String(next)
	return nil
}

// decodeUnionBranch checks required keys only while selecting an untagged branch.
func decodeUnionBranch[T any](data []byte, dst *T, nullable bool, required ...string) error {
	if !nullable && bytes.Equal(bytes.TrimSpace(data), []byte("null")) {
		return &json.UnmarshalTypeError{Value: "null", Type: reflect.TypeFor[T]()}
	}
	if len(required) != 0 {
		var object map[string]json.RawMessage
		if err := json.Unmarshal(data, &object); err != nil {
			return err
		}
		for _, key := range required {
			if _, ok := object[key]; !ok {
				return &json.UnmarshalTypeError{Value: "object", Type: reflect.TypeFor[T]()}
			}
		}
	}
	return json.Unmarshal(data, dst)
}

"#;
