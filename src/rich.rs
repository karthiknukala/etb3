//! Structured mathematical objects lowered to PVS for elaboration.
use crate::{Result, model::identifier};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Type {
    Named(String),
    Apply(String, Vec<Expression>),
    Function(Vec<Binder>, Box<Type>),
    Tuple(Vec<Type>),
    Record(Vec<Binder>),
    Subtype(Box<Binder>, Box<Expression>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Binder {
    pub name: String,
    pub ty: Type,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Expression {
    Name(String),
    Integer(i64),
    Bool(bool),
    Apply(Box<Expression>, Vec<Expression>),
    Lambda(Vec<Binder>, Box<Expression>),
    Forall(Vec<Binder>, Box<Expression>),
    Exists(Vec<Binder>, Box<Expression>),
    Tuple(Vec<Expression>),
    Record(Vec<(String, Expression)>),
    Field(Box<Expression>, String),
    If(Box<Expression>, Box<Expression>, Box<Expression>),
    Binary(String, Box<Expression>, Box<Expression>),
    Not(Box<Expression>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Parameter {
    Type(String),
    Value(Binder),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TheoryRef {
    pub name: String,
    #[serde(default)]
    pub arguments: Vec<Expression>,
    #[serde(default)]
    pub interpretations: Vec<(String, Expression)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Constructor {
    pub name: String,
    pub recognizer: String,
    pub fields: Vec<Binder>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Declaration {
    Type(String, Type),
    AbstractType(String),
    Constant(Binder),
    Definition {
        name: String,
        arguments: Vec<Binder>,
        result: Type,
        body: Expression,
        measure: Option<Expression>,
    },
    Inductive {
        name: String,
        arguments: Vec<Binder>,
        body: Expression,
    },
    Theorem(String, Expression),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Unit {
    Theory {
        name: String,
        parameters: Vec<Parameter>,
        imports: Vec<TheoryRef>,
        declarations: Vec<Declaration>,
    },
    Datatype {
        name: String,
        parameters: Vec<Parameter>,
        constructors: Vec<Constructor>,
    },
}

fn name(text: &str) -> Result<&str> {
    if identifier(text) {
        Ok(text)
    } else {
        Err(format!("invalid mathematical identifier {text}").into())
    }
}
fn joined<T>(items: &[T], f: impl FnMut(&T) -> Result<String>) -> Result<String> {
    Ok(items.iter().map(f).collect::<Result<Vec<_>>>()?.join(", "))
}
fn optional_list(prefix: &str, body: String, suffix: &str) -> String {
    if body.is_empty() {
        body
    } else {
        format!("{prefix}{body}{suffix}")
    }
}

impl Binder {
    pub fn pvs(&self) -> Result<String> {
        Ok(format!("{}: {}", name(&self.name)?, self.ty.pvs()?))
    }
}
impl Type {
    pub fn pvs(&self) -> Result<String> {
        Ok(match self {
            Self::Named(n) => name(n)?.to_owned(),
            Self::Apply(n, a) => format!("{}[{}]", name(n)?, joined(a, Expression::pvs)?),
            Self::Function(a, b) => format!("[{} -> {}]", joined(a, Binder::pvs)?, b.pvs()?),
            Self::Tuple(a) => format!("[{}]", joined(a, Type::pvs)?),
            Self::Record(a) => format!("[# {} #]", joined(a, Binder::pvs)?),
            Self::Subtype(b, p) => format!("{{{} | {}}}", b.pvs()?, p.pvs()?),
        })
    }
}
impl Expression {
    pub fn pvs(&self) -> Result<String> {
        Ok(match self {
            Self::Name(n) => name(n)?.to_owned(),
            Self::Integer(n) => n.to_string(),
            Self::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Self::Apply(f, a) => format!("{}({})", f.pvs()?, joined(a, Self::pvs)?),
            Self::Lambda(a, b) | Self::Forall(a, b) | Self::Exists(a, b) => {
                let keyword = match self {
                    Self::Lambda(..) => "LAMBDA",
                    Self::Forall(..) => "FORALL",
                    _ => "EXISTS",
                };
                format!("({keyword} ({}): {})", joined(a, Binder::pvs)?, b.pvs()?)
            }
            Self::Tuple(a) => format!("({})", joined(a, Self::pvs)?),
            Self::Record(fields) => format!(
                "(# {} #)",
                joined(fields, |(n, v)| Ok(format!("{} := {}", name(n)?, v.pvs()?)))?
            ),
            Self::Field(record, field) => format!("({})`{}", record.pvs()?, name(field)?),
            Self::If(b, x, y) => format!(
                "(IF {} THEN {} ELSE {} ENDIF)",
                b.pvs()?,
                x.pvs()?,
                y.pvs()?
            ),
            Self::Not(e) => format!("(NOT {})", e.pvs()?),
            Self::Binary(op, a, b) => {
                if ![
                    "=", "/=", "+", "-", "*", "/", "<", "<=", ">", ">=", "AND", "OR", "IMPLIES",
                    "IFF",
                ]
                .contains(&op.as_str())
                {
                    return Err(format!("unsupported binary operation {op}").into());
                }
                format!("({} {op} {})", a.pvs()?, b.pvs()?)
            }
        })
    }
}
impl Parameter {
    fn pvs(&self) -> Result<String> {
        match self {
            Self::Type(n) => Ok(format!("{}: TYPE+", name(n)?)),
            Self::Value(b) => b.pvs(),
        }
    }
}
impl TheoryRef {
    fn pvs(&self) -> Result<String> {
        let args = optional_list("[", joined(&self.arguments, Expression::pvs)?, "]");
        let mapping = optional_list(
            "{{",
            joined(&self.interpretations, |(n, e)| {
                Ok(format!("{} := {}", name(n)?, e.pvs()?))
            })?,
            "}}",
        );
        Ok(format!("{}{args}{mapping}", name(&self.name)?))
    }
}
impl Declaration {
    fn pvs(&self) -> Result<String> {
        Ok(match self {
            Self::Type(n, t) => format!("{}: TYPE = {}", name(n)?, t.pvs()?),
            Self::AbstractType(n) => format!("{}: TYPE+", name(n)?),
            Self::Constant(b) => b.pvs()?,
            Self::Theorem(n, f) => format!("{}: THEOREM {}", name(n)?, f.pvs()?),
            Self::Definition {
                name: n,
                arguments,
                result,
                body,
                measure,
            } => {
                let args = optional_list("(", joined(arguments, Binder::pvs)?, ")");
                let recursive = if measure.is_some() { "RECURSIVE " } else { "" };
                let measure = measure
                    .as_ref()
                    .map(Expression::pvs)
                    .transpose()?
                    .map_or_else(String::new, |e| format!(" MEASURE {e}"));
                format!(
                    "{}{args}: {recursive}{} = {}{measure}",
                    name(n)?,
                    result.pvs()?,
                    body.pvs()?
                )
            }
            Self::Inductive {
                name: n,
                arguments,
                body,
            } => {
                let args = optional_list("(", joined(arguments, Binder::pvs)?, ")");
                format!("{}{args}: INDUCTIVE bool = {}", name(n)?, body.pvs()?)
            }
        })
    }
}
impl Unit {
    pub fn name(&self) -> Result<&str> {
        match self {
            Self::Theory { name: n, .. } | Self::Datatype { name: n, .. } => name(n),
        }
    }
    pub fn pvs(&self) -> Result<String> {
        let n = self.name()?;
        let (parameters, kind, body) = match self {
            Self::Theory {
                parameters,
                imports,
                declarations,
                ..
            } => {
                let mut body = Vec::new();
                if !imports.is_empty() {
                    body.push(format!("IMPORTING {}", joined(imports, TheoryRef::pvs)?));
                }
                body.extend(
                    declarations
                        .iter()
                        .map(Declaration::pvs)
                        .collect::<Result<Vec<_>>>()?,
                );
                (parameters, "THEORY", body)
            }
            Self::Datatype {
                parameters,
                constructors,
                ..
            } => {
                if constructors.is_empty() {
                    return Err("datatype needs a constructor".into());
                }
                let body = constructors
                    .iter()
                    .map(|c| {
                        let args = optional_list("(", joined(&c.fields, Binder::pvs)?, ")");
                        Ok(format!(
                            "{}{args}: {}",
                            name(&c.name)?,
                            name(&c.recognizer)?
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                (parameters, "DATATYPE", body)
            }
        };
        let params = optional_list("[", joined(parameters, Parameter::pvs)?, "]");
        Ok(format!(
            "{n}{params}: {kind}\nBEGIN\n  {}\nEND {n}\n",
            body.join("\n  ")
        ))
    }
}
