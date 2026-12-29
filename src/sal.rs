//! Lower the native SXML printed by SAL's sxml/pp to the transition model.
use crate::{
    Result,
    evidence::{digest, hex},
    model::{Expr, Model, Sort, TransitionSystem, Variable, identifier},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[derive(Debug)]
enum Node<'a> {
    Atom(&'a str),
    List(Vec<Node<'a>>),
}

impl<'a> Node<'a> {
    fn tag(&self) -> Result<&'a str> {
        if let Self::List(items) = self
            && let Some(Self::Atom(tag)) = items.first()
        {
            return Ok(tag);
        }
        Err("expected a tagged SAL SXML node".into())
    }

    fn children(&self, tag: &str) -> Result<&[Self]> {
        if let Self::List(items) = self
            && self.tag()? == tag
        {
            return Ok(&items[1..]);
        }
        Err(format!("expected SAL SXML {tag}, found {}", self.tag()?).into())
    }

    fn exact<const N: usize>(&self, tag: &str) -> Result<&[Self; N]> {
        self.children(tag)?
            .try_into()
            .map_err(|_| format!("unexpected {tag} shape").into())
    }

    fn word(&self, tag: &str) -> Result<&'a str> {
        let [Self::Atom(word)] = self.exact(tag)? else {
            return Err(format!("expected a word in {tag}").into());
        };
        Ok(word)
    }
}

fn parse(source: &str) -> Result<Node<'_>> {
    if source.len() > 1_000_000 {
        return Err("SAL SXML exceeds the input limit".into());
    }
    fn next<'a>(source: &mut &'a str, depth: usize) -> Result<Node<'a>> {
        if depth >= 96 {
            return Err("SAL SXML nesting limit".into());
        }
        *source = source.trim_start();
        match source.as_bytes().first() {
            Some(b'(') => {
                *source = &source[1..];
                let mut items = Vec::new();
                loop {
                    *source = source.trim_start();
                    if let Some(rest) = source.strip_prefix(')') {
                        *source = rest;
                        return Ok(Node::List(items));
                    }
                    items.push(next(source, depth + 1)?);
                }
            }
            Some(b'"') => {
                let tail = &source[1..];
                let end = tail.find('"').ok_or("unterminated SAL SXML string")?;
                let word = &tail[..end];
                if word.contains('\\') {
                    return Err("unsupported escape in SAL SXML string".into());
                }
                *source = &tail[end + 1..];
                Ok(Node::Atom(word))
            }
            Some(b')') | None => Err("unexpected end or ')' in SAL SXML".into()),
            _ => {
                let end = source
                    .find(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '"'))
                    .unwrap_or(source.len());
                let word = &source[..end];
                *source = &source[end..];
                Ok(Node::Atom(word))
            }
        }
    }
    let mut rest = source;
    let root = next(&mut rest, 0)?;
    if !rest.trim().is_empty() {
        return Err("trailing data after SAL SXML context".into());
    }
    Ok(root)
}

fn numeral(node: &Node<'_>) -> Result<i128> {
    match node.tag()? {
        "NUMERAL" => Ok(node.word("NUMERAL")?.parse()?),
        "APPLICATION" => {
            let [op, args] = node.exact("APPLICATION")?;
            let [zero, value] = args.exact("TUPLELITERAL")?;
            if op.word("NAMEEXPR")? == "-" && numeral(zero)? == 0 {
                numeral(value)?
                    .checked_neg()
                    .ok_or_else(|| "SAL integer literal overflow".into())
            } else {
                Err("expected constant SAL integer bound".into())
            }
        }
        _ => Err("expected SAL integer literal".into()),
    }
}

fn ident(word: &str) -> Result<&str> {
    if identifier(word) && !word.to_ascii_lowercase().starts_with("etb_") {
        Ok(word)
    } else {
        Err(format!("unsupported SAL identifier {word:?}").into())
    }
}

fn arithmetic_sort(left: &Sort, right: &Sort) -> Option<Sort> {
    match (left, right) {
        (Sort::Int, Sort::Int) => Some(Sort::Int),
        (Sort::Int | Sort::Real, Sort::Int | Sort::Real) => Some(Sort::Real),
        _ => None,
    }
}

struct Names {
    current: BTreeMap<String, (String, Sort)>,
    state: BTreeSet<String>,
}

impl Names {
    fn reference(&self, node: &Node<'_>, primed: bool) -> Result<(Expr, Sort)> {
        let name = node.word("NAMEEXPR")?;
        if !primed && matches!(name, "TRUE" | "FALSE") {
            return Ok((Expr::atom(name.to_ascii_lowercase()), Sort::Bool));
        }
        let (target, sort) = self
            .current
            .get(name)
            .ok_or_else(|| format!("unknown SAL name {name}"))?;
        if primed && !self.state.contains(target) {
            return Err(format!("unsupported primed SAL input {name}").into());
        }
        Ok((
            Expr::atom(if primed {
                format!("etb_next_{target}")
            } else {
                target.clone()
            }),
            sort.clone(),
        ))
    }

    fn expr(&self, node: &Node<'_>, allow_next: bool) -> Result<(Expr, Sort)> {
        match node.tag()? {
            "NAMEEXPR" => self.reference(node, false),
            "NEXTOPERATOR" if allow_next => {
                let [name] = node.exact("NEXTOPERATOR")?;
                self.reference(name, true)
            }
            "NUMERAL" => Ok((Expr::atom(numeral(node)?.to_string()), Sort::Int)),
            "CONDITIONAL" => {
                let [condition, yes, no] = node.exact("CONDITIONAL")?;
                let condition = self.boolean(condition, allow_next)?;
                let (yes, sort) = self.expr(yes, allow_next)?;
                let (no, other) = self.expr(no, allow_next)?;
                let sort = if sort == other {
                    sort
                } else {
                    arithmetic_sort(&sort, &other)
                        .ok_or("SAL conditional branches have incompatible sorts")?
                };
                Ok((Expr::call("ite", [condition, yes, no]), sort))
            }
            "APPLICATION" => {
                let [operator, args] = node.exact("APPLICATION")?;
                let operator = operator.word("NAMEEXPR")?;
                let args = if args.tag()? == "TUPLELITERAL" {
                    args.children("TUPLELITERAL")?
                } else {
                    std::slice::from_ref(args)
                };
                let args = args
                    .iter()
                    .map(|n| self.expr(n, allow_next))
                    .collect::<Result<Vec<_>>>()?;
                let all = |sort| args.iter().all(|(_, s)| *s == sort);
                let same = args.len() == 2 && args[0].1 == args[1].1;
                let arithmetic = match args.as_slice() {
                    [(_, lhs), (_, rhs)] => arithmetic_sort(lhs, rhs),
                    _ => None,
                };
                let (op, sort) = match operator {
                    "NOT" if args.len() == 1 && all(Sort::Bool) => ("not", Sort::Bool),
                    "AND" | "OR" if args.len() >= 2 && all(Sort::Bool) => {
                        (if operator == "AND" { "and" } else { "or" }, Sort::Bool)
                    }
                    "=>" | "<=>" | "XOR" if args.len() == 2 && all(Sort::Bool) => (
                        match operator {
                            "<=>" => "=",
                            "XOR" => "/=",
                            _ => "=>",
                        },
                        Sort::Bool,
                    ),
                    "=" | "/=" if same || arithmetic.is_some() => (operator, Sort::Bool),
                    "<" | "<=" | ">" | ">=" if arithmetic.is_some() => (operator, Sort::Bool),
                    "+" | "-" | "*" if let Some(sort) = arithmetic => (operator, sort),
                    _ => {
                        return Err(
                            format!("unsupported or ill-typed SAL application {operator}").into(),
                        );
                    }
                };
                Ok((Expr::call(op, args.into_iter().map(|(e, _)| e)), sort))
            }
            tag => Err(format!("unsupported SAL SXML expression {tag}").into()),
        }
    }

    fn boolean(&self, node: &Node<'_>, next: bool) -> Result<Expr> {
        let (expr, sort) = self.expr(node, next)?;
        if sort != Sort::Bool {
            return Err("expected a Boolean SAL expression".into());
        }
        Ok(expr)
    }

    fn assignments(
        &self,
        nodes: &[Node<'_>],
        transition: bool,
    ) -> Result<(Vec<Expr>, BTreeSet<String>)> {
        let mut terms = Vec::new();
        let mut assigned = BTreeSet::new();
        for assignment in nodes {
            let [lhs, rhs] = assignment.exact("SIMPLEDEFINITION")?;
            let lhs = if transition {
                &lhs.exact::<1>("NEXTOPERATOR")?[0]
            } else {
                lhs
            };
            let name = lhs.word("NAMEEXPR")?;
            let (target, sort) = self
                .current
                .get(name)
                .ok_or("unknown SAL assignment target")?;
            if !self.state.contains(target) || !assigned.insert(target.clone()) {
                return Err(format!("invalid or repeated SAL assignment to {name}").into());
            }
            let (lhs, _) = self.reference(lhs, transition)?;
            let (rhs, other) = self.expr(&rhs.exact::<1>("RHSEXPRESSION")?[0], transition)?;
            if *sort != other && !(*sort == Sort::Real && other == Sort::Int) {
                return Err(format!("SAL assignment sort mismatch for {name}").into());
            }
            terms.push(Expr::call("=", [lhs, rhs]));
        }
        Ok((terms, assigned))
    }

    fn commands(&self, commands: &Node<'_>, predicates: &mut Vec<Expr>) -> Result<Expr> {
        let mut guards = Vec::new();
        let mut branches = Vec::new();
        let mut else_seen = false;
        for command in commands.children("SOMECOMMANDS")? {
            if else_seen {
                return Err("SAL ELSE command must be last".into());
            }
            let command = match command.tag()? {
                tag @ ("LABELEDCOMMAND" | "LABELEDELSECOMMAND") => {
                    let [label, body] = command.exact(tag)?;
                    ident(label.word("LABEL")?)?;
                    let expected = if tag == "LABELEDCOMMAND" {
                        "GUARDEDCOMMAND"
                    } else {
                        "ELSECOMMAND"
                    };
                    body.children(expected)?;
                    body
                }
                _ => command,
            };
            let (guard, assignments) = if command.tag()? == "ELSECOMMAND" {
                let [assignments] = command.exact("ELSECOMMAND")?;
                else_seen = true;
                let guard = Expr::all(guards.iter().cloned().map(Expr::negate));
                (guard, assignments)
            } else {
                let [guard, assignments] = command.exact("GUARDEDCOMMAND")?;
                let guard = self.boolean(&guard.exact::<1>("GUARD")?[0], false)?;
                guards.push(guard.clone());
                (guard, assignments)
            };
            predicates.push(guard.clone());
            let (mut terms, assigned) =
                self.assignments(assignments.children("ASSIGNMENTS")?, true)?;
            terms.extend(
                self.state
                    .difference(&assigned)
                    .map(|v| Expr::call("=", [Expr::atom(format!("etb_next_{v}")), Expr::atom(v)])),
            );
            branches.push(Expr::all(std::iter::once(guard).chain(terms)));
        }
        match branches.len() {
            0 => Err("empty SAL transition command set".into()),
            1 => Ok(branches.remove(0)),
            _ => Ok(Expr::call("or", branches)),
        }
    }
}

pub struct Imported {
    pub context: String,
    pub module: String,
    pub property: String,
    pub model: Model,
}

pub fn import(source: &str) -> Result<Imported> {
    let root = parse(source)?;
    let [name, params, body] = root.exact("CONTEXT")?;
    let context = ident(name.word("IDENTIFIER")?)?;
    params.exact::<0>("PARAMETERS")?;
    let (mut module, mut theorem) = (None, None);
    for decl in body.children("CONTEXTBODY")? {
        match decl.tag()? {
            "MODULEDECLARATION" if module.is_none() => module = Some(decl),
            "ASSERTIONDECLARATION" if theorem.is_none() => theorem = Some(decl),
            tag => return Err(format!(
                "unsupported SAL context declaration {tag}; export one base module and one theorem"
            )
            .into()),
        }
    }
    let [module_id, params, base] = module
        .ok_or("missing SAL module")?
        .exact("MODULEDECLARATION")?;
    let module = ident(module_id.word("IDENTIFIER")?)?;
    params.exact::<0>("VARDECLS")?;
    let [property, form, models] = theorem
        .ok_or("missing SAL theorem")?
        .exact("ASSERTIONDECLARATION")?;
    let property = ident(property.word("IDENTIFIER")?)?;
    if form.word("ASSERTIONFORM")? != "theorem" {
        return Err("expected a SAL THEOREM".into());
    }
    let [instance, goal] = models.exact("MODULEMODELS")?;
    let [selected, actuals] = instance.exact("MODULEINSTANCE")?;
    if selected.word("MODULENAME")? != module {
        return Err("SAL theorem names another module".into());
    }
    actuals.exact::<0>("MODULEACTUALS")?;
    let [operator, goal] = goal.exact("APPLICATION")?;
    if operator.word("NAMEEXPR")? != "G" {
        return Err("only SAL safety theorems G(state predicate) are supported".into());
    }

    let mut names = Names {
        current: BTreeMap::new(),
        state: BTreeSet::new(),
    };
    let mut state = Vec::new();
    let mut inputs = Vec::new();
    let mut domain = Vec::new();
    let mut next_domain = Vec::new();
    let mut input_domain = Vec::new();
    let (mut init, mut transition) = (None, None);
    for decl in base.children("BASEMODULE")? {
        let tag = decl.tag()?;
        match tag {
            "LOCALDECL" | "OUTPUTDECL" | "INPUTDECL" => {
                for var in decl.children(tag)? {
                    let [name, ty] = var.exact("VARDECL")?;
                    let name = ident(name.word("IDENTIFIER")?)?;
                    let target = format!("sal_{name}");
                    let is_input = tag == "INPUTDECL";
                    let (sort, bounds) = match ty.tag()? {
                        "TYPENAME" => match ty.word("TYPENAME")? {
                            "BOOLEAN" => (Sort::Bool, None),
                            "INTEGER" => (Sort::Int, None),
                            "REAL" => (Sort::Real, None),
                            "NATURAL" => (Sort::Int, Some((0, None))),
                            t => return Err(format!("unsupported SAL type {t}").into()),
                        },
                        "SUBRANGE" => {
                            let [low, high] = ty.exact("SUBRANGE")?;
                            let (low, high) = (numeral(low)?, numeral(high)?);
                            if low > high {
                                return Err("empty SAL subrange".into());
                            }
                            (Sort::Int, Some((low, Some(high))))
                        }
                        t => return Err(format!("unsupported SAL type {t}").into()),
                    };
                    if names
                        .current
                        .insert(name.into(), (target.clone(), sort.clone()))
                        .is_some()
                    {
                        return Err(format!("duplicate SAL variable {name}").into());
                    }
                    if let Some((lo, hi)) = bounds {
                        let bounds = |v: &str| {
                            std::iter::once(Expr::call(
                                "<=",
                                [Expr::atom(lo.to_string()), Expr::atom(v)],
                            ))
                            .chain(hi.map(|hi| {
                                Expr::call("<=", [Expr::atom(v), Expr::atom(hi.to_string())])
                            }))
                            .collect::<Vec<_>>()
                        };
                        if is_input {
                            input_domain.extend(bounds(&target));
                        } else {
                            domain.extend(bounds(&target));
                            next_domain.extend(bounds(&format!("etb_next_{target}")));
                        }
                    }
                    let variable = Variable {
                        name: target.clone(),
                        sort,
                    };
                    if is_input {
                        inputs.push(variable);
                    } else {
                        names.state.insert(target);
                        state.push(variable);
                    }
                }
            }
            "INITDECL" if init.is_none() => init = Some(decl),
            "TRANSDECL" if transition.is_none() => transition = Some(decl),
            _ => return Err(format!("unsupported SAL module declaration {tag}").into()),
        }
    }
    let (initial, _) = names.assignments(
        init.ok_or("missing SAL initialization")?
            .children("INITDECL")?,
        false,
    )?;
    let [commands] = transition
        .ok_or("missing SAL transition")?
        .exact("TRANSDECL")?;
    let mut predicates = domain.clone();
    let transitions = names.commands(commands, &mut predicates)?;
    let property_formula = names.boolean(goal, false)?;
    let input_names: BTreeSet<_> = inputs.iter().map(|v| v.name.as_str()).collect();
    let state_predicate = |expr: &Expr| {
        let mut symbols = BTreeSet::new();
        expr.symbols(&mut symbols);
        !symbols.iter().any(|n| input_names.contains(n.as_str()))
    };
    if !initial.iter().all(state_predicate) || !state_predicate(&property_formula) {
        return Err(
            "SAL initialization and safety theorem must refer only to state variables".into(),
        );
    }
    predicates.retain(state_predicate);
    let initial = Expr::all(domain.iter().cloned().chain(initial));
    let transition = Expr::all(
        domain
            .into_iter()
            .chain(next_domain)
            .chain(input_domain)
            .chain([transitions]),
    );
    let model = Model::new(TransitionSystem {
        name: context.into(),
        state,
        inputs,
        constants: Vec::new(),
        initial: initial.to_string(),
        transition: transition.to_string(),
        property: property_formula.to_string(),
        predicates: predicates
            .into_iter()
            .filter(|p| *p != Expr::atom("true"))
            .map(|e| e.to_string())
            .collect(),
    })?;
    Ok(Imported {
        context: context.into(),
        module: module.into(),
        property: property.into(),
        model,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub well_formed: PathBuf,
    pub exporter: PathBuf,
    pub model_checker: PathBuf,
    pub model_checker_arguments: Vec<String>,
    pub components: Vec<PathBuf>,
    pub environment: BTreeMap<String, String>,
    pub max_source_bytes: usize,
    pub limits: crate::providers::process::Limits,
}

impl Configuration {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let base = path.parent().ok_or("SAL configuration has no parent")?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)?;
        for tool in [
            &mut config.well_formed,
            &mut config.exporter,
            &mut config.model_checker,
        ] {
            // Preserve the executable name in case SAL dispatches on argv[0].
            *tool = base.join(&tool);
        }
        for component in &mut config.components {
            *component = base.join(&component).canonicalize()?;
        }
        config.limits.validate()?;
        if config.max_source_bytes == 0 {
            return Err("SAL source byte limit must be positive".into());
        }
        Ok(config)
    }

    pub fn execution_id(&self) -> Result<String> {
        let tools = [&self.well_formed, &self.exporter, &self.model_checker]
            .map(|tool| fs::read(tool).map(|bytes| hex(&digest(&bytes))));
        let [well_formed, export, model_check] = tools;
        self.identify(&well_formed?, &export?, &model_check?)
    }

    fn identify(&self, well_formed: &str, export: &str, model_check: &str) -> Result<String> {
        let components = self
            .components
            .iter()
            .map(|path| Ok(digest(&fs::read(path)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(hex(&crate::evidence::id(&(
            self,
            components,
            well_formed,
            export,
            model_check,
        ))?))
    }

    fn run(&self, executable: &Path, operation: &str, args: &[&str], work: &Path) -> Result<Check> {
        let executable_sha256 = hex(&digest(&fs::read(executable)?));
        let output = self.limits.batch(
            Command::new(executable)
                .current_dir(work)
                .env_clear()
                .envs(&self.environment)
                .args(args),
        )?;
        Check::new(
            operation,
            executable_sha256,
            args.iter().map(|s| (*s).into()).collect(),
            output,
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    pub command: String,
    pub executable_sha256: String,
    pub arguments: Vec<String>,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}
impl Check {
    fn new(
        command: &str,
        executable_sha256: String,
        arguments: Vec<String>,
        output: Output,
    ) -> Result<Self> {
        Ok(Self {
            command: command.into(),
            executable_sha256,
            arguments,
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout)?,
            stderr: String::from_utf8(output.stderr)?,
        })
    }
    fn success(&self) -> Result<()> {
        if self.code == Some(0) {
            Ok(())
        } else {
            Err(
                format!("{} failed: {} {}", self.command, self.stdout, self.stderr)
                    .trim()
                    .to_owned()
                    .into(),
            )
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Export {
    pub sxml: String,
    pub execution_id: String,
    pub well_formed: Check,
    pub native_export: Check,
    pub model_check: Check,
}

#[derive(PartialEq, Eq)]
pub enum Verdict {
    Proved,
    Counterexample,
}

pub fn verdict(check: &Check) -> Result<Verdict> {
    check.success()?;
    let proved = check.stdout.lines().any(|line| line.trim() == "proved.");
    let counterexample = check
        .stdout
        .lines()
        .any(|line| line.trim() == "Counterexample:");
    match (proved, counterexample) {
        (true, false) => Ok(Verdict::Proved),
        (false, true) => Ok(Verdict::Counterexample),
        _ => Err(format!(
            "SAL model checking produced no unambiguous verdict: {} {}",
            check.stdout, check.stderr
        )
        .into()),
    }
}

pub fn export(
    config: &Configuration,
    context: &str,
    property: &str,
    source: &str,
) -> Result<Export> {
    let context = ident(context)?;
    ident(property)?;
    if source.len() > config.max_source_bytes {
        return Err("SAL source exceeds input limit".into());
    }
    let work = tempfile::tempdir()?;
    let name = format!("{context}.sal");
    fs::write(work.path().join(&name), source)?;
    let well_formed = config.run(&config.well_formed, "sal-wfc", &[&name], work.path())?;
    well_formed.success()?;
    let exporter = "export.scm";
    fs::write(
        work.path().join(exporter),
        format!("(sxml/pp (sal->sxml \"{name}\" *sal-env*))\n"),
    )?;
    let native_export = config.run(&config.exporter, "salenv", &[exporter], work.path())?;
    native_export.success()?;
    let sxml = native_export.stdout.clone();
    let imported = import(&sxml)?;
    if imported.context != context || imported.property != property {
        return Err("SAL export does not match requested context and theorem".into());
    }
    let mut args: Vec<_> = config
        .model_checker_arguments
        .iter()
        .map(String::as_str)
        .collect();
    args.extend([name.as_str(), property]);
    let model_check = config.run(&config.model_checker, "model_check", &args, work.path())?;
    let execution_id = config.identify(
        &well_formed.executable_sha256,
        &native_export.executable_sha256,
        &model_check.executable_sha256,
    )?;
    verdict(&model_check)?;
    Ok(Export {
        sxml,
        execution_id,
        well_formed,
        native_export,
        model_check,
    })
}

#[cfg(feature = "federation")]
pub(crate) fn check_export(report: &Export, context: &str, theorem: &str) -> Result<()> {
    let filename = format!("{context}.sal");
    if report.well_formed.command != "sal-wfc"
        || report.well_formed.arguments != [filename.as_str()]
        || report.well_formed.code != Some(0)
        || report.native_export.command != "salenv"
        || report.native_export.arguments != ["export.scm"]
        || report.native_export.code != Some(0)
        || report.model_check.command != "model_check"
        || !report
            .model_check
            .arguments
            .ends_with(&[filename, theorem.into()])
    {
        return Err("SAL attestation contains unexpected tool operations or status".into());
    }
    if verdict(&report.model_check)? == Verdict::Counterexample {
        return Err("SAL reported a counterexample for the requested theorem".into());
    }
    Ok(())
}
