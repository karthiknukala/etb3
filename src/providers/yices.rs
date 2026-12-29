use crate::workflow::Solver;
use crate::{
    Result,
    model::{Expr, Sort, Variable},
};
use libloading::Library;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

type Ptr = *mut c_void;
static NATIVE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Sat,
    Unsat,
    Unknown,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Answer {
    pub outcome: Outcome,
    pub values: BTreeMap<String, String>,
    pub native_model: Option<String>,
}

pub struct Yices {
    lib: Library,
    context: Handle,
    declarations: BTreeMap<String, (Sort, i32)>,
    abstract_types: std::collections::BTreeSet<String>,
    pub mcsat: bool,
    pub version: String,
    pub path: String,
    nonlinear: bool,
    _guard: MutexGuard<'static, ()>,
}

struct Handle(Ptr, unsafe extern "C" fn(Ptr));
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { (self.1)(self.0) };
        }
    }
}

#[repr(C)]
struct Interpolation {
    a: Ptr,
    b: Ptr,
    interpolant: i32,
    model: Ptr,
}

#[repr(C)]
struct TermVector {
    capacity: u32,
    size: u32,
    data: *mut i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModuloModel {
    pub outcome: Outcome,
    pub interpolant: Option<Expr>,
}

macro_rules! symbol {
    ($lib:expr, $name:ident, ($($arg:ty),*) -> $out:ty) => {{
        // The signatures below mirror the Yices C API. Handles never leave their owner thread.
        unsafe { *$lib.get::<unsafe extern "C" fn($($arg),*) -> $out>(concat!(stringify!($name), "\0").as_bytes())? }
    }};
}

impl Yices {
    pub fn open(path: &Path, solver: Solver, interpolation: bool) -> Result<Self> {
        let nonlinear = solver == Solver::Mcsat;
        let guard = NATIVE.lock().map_err(|_| "Yices lock poisoned")?;
        let lib = unsafe { Library::new(path)? };
        let init = symbol!(lib,yices_init,()->());
        let exit = symbol!(lib,yices_exit,()->());
        let capability = symbol!(lib,yices_has_mcsat,()->i32);
        let mcsat = unsafe { capability() } != 0;
        if nonlinear && !mcsat {
            return Err("nonlinear profile requires an MCSAT-enabled Yices library".into());
        }
        let version = unsafe {
            let version = lib.get::<*const *const c_char>(b"yices_version\0")?;
            CStr::from_ptr(**version).to_string_lossy().into_owned()
        };
        unsafe { init() };
        let context = match Self::context(&lib, nonlinear, interpolation) {
            Ok(c) => c,
            Err(e) => {
                unsafe { exit() };
                return Err(e);
            }
        };
        Ok(Self {
            lib,
            context,
            declarations: BTreeMap::new(),
            abstract_types: Default::default(),
            mcsat,
            version,
            path: path.display().to_string(),
            nonlinear,
            _guard: guard,
        })
    }

    fn context(lib: &Library, nonlinear: bool, interpolation: bool) -> Result<Handle> {
        let new = symbol!(lib,yices_new_config,()->Ptr);
        let free = symbol!(lib,yices_free_config,(Ptr)->());
        let set = symbol!(lib,yices_set_config,(Ptr,*const c_char,*const c_char)->i32);
        let make = symbol!(lib,yices_new_context,(Ptr)->Ptr);
        let free_context = symbol!(lib,yices_free_context,(Ptr)->());
        let config = Handle(unsafe { new() }, free);
        let solver = if nonlinear { "mcsat" } else { "dpllt" };
        let mut settings = vec![("mode", "push-pop"), ("solver-type", solver)];
        if interpolation {
            settings.push(("model-interpolation", "true"));
        }
        for (name, val) in settings {
            let name = CString::new(name)?;
            let val = CString::new(val)?;
            if unsafe { set(config.0, name.as_ptr(), val.as_ptr()) } != 0 {
                return Err(Self::error(lib)?.into());
            }
        }
        let ptr = unsafe { make(config.0) };
        if ptr.is_null() {
            return Err(Self::error(lib)?.into());
        }
        Ok(Handle(ptr, free_context))
    }

    fn error(lib: &Library) -> Result<String> {
        let f = symbol!(lib,yices_error_string,()->*mut c_char);
        let free = symbol!(lib,yices_free_string,(*mut c_char)->());
        let ptr = unsafe { f() };
        if ptr.is_null() {
            return Ok("Yices operation failed".into());
        }
        let msg = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
        unsafe { free(ptr) };
        Ok(msg)
    }

    fn declare_sorts(&mut self, sort: &Sort) -> Result<()> {
        match sort {
            Sort::Abstract(name) if !self.abstract_types.contains(name) => {
                let ty = symbol!(self.lib,yices_new_uninterpreted_type,()->i32);
                let set = symbol!(self.lib,yices_set_type_name,(i32,*const c_char)->i32);
                let id = unsafe { ty() };
                if id < 0 || unsafe { set(id, CString::new(name.as_str())?.as_ptr()) } != 0 {
                    return Err(Self::error(&self.lib)?.into());
                }
                self.abstract_types.insert(name.clone());
            }
            Sort::Function(args, out) => {
                for a in args {
                    self.declare_sorts(a)?;
                }
                self.declare_sorts(out)?;
            }
            _ => {}
        }
        Ok(())
    }
    fn declarations(&mut self, vars: &[Variable]) -> Result<()> {
        let parse = symbol!(self.lib,yices_parse_type,(*const c_char)->i32);
        let term = symbol!(self.lib,yices_new_uninterpreted_term,(i32)->i32);
        let name = symbol!(self.lib,yices_set_term_name,(i32,*const c_char)->i32);
        for var in vars {
            if let Some((s, _)) = self.declarations.get(&var.name) {
                if s != &var.sort {
                    return Err("conflicting Yices variable declarations".into());
                }
                continue;
            }
            self.declare_sorts(&var.sort)?;
            let ty = CString::new(var.sort.yices())?;
            let tau = unsafe { parse(ty.as_ptr()) };
            if tau < 0 {
                return Err(Self::error(&self.lib)?.into());
            }
            let name_str = CString::new(var.name.as_str())?;
            let id = unsafe { term(tau) };
            if id < 0 || unsafe { name(id, name_str.as_ptr()) } != 0 {
                return Err(Self::error(&self.lib)?.into());
            }
            self.declarations
                .insert(var.name.clone(), (var.sort.clone(), id));
        }
        Ok(())
    }

    fn parse(&self, e: &Expr) -> Result<i32> {
        let parse = symbol!(self.lib,yices_parse_term,(*const c_char)->i32);
        let source = CString::new(e.native_yices())?;
        let t = unsafe { parse(source.as_ptr()) };
        if t < 0 {
            return Err(format!("{} in {e}", Self::error(&self.lib)?).into());
        }
        Ok(t)
    }

    fn print_term(&self, t: i32) -> Result<String> {
        let print = symbol!(self.lib,yices_term_to_string,(i32,u32,u32,u32)->*mut c_char);
        self.owned_string(unsafe { print(t, u32::MAX, u32::MAX, 0) })
    }

    fn owned_string(&self, ptr: *mut c_char) -> Result<String> {
        if ptr.is_null() {
            return Err(Self::error(&self.lib)?.into());
        }
        let free = symbol!(self.lib,yices_free_string,(*mut c_char)->());
        let result = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
        unsafe { free(ptr) };
        Ok(result)
    }

    fn assert(&self, ctx: Ptr, e: &Expr) -> Result<()> {
        let assert = symbol!(self.lib,yices_assert_formula,(Ptr,i32)->i32);
        if unsafe { assert(ctx, self.parse(e)?) } < 0 {
            return Err(Self::error(&self.lib)?.into());
        }
        Ok(())
    }

    pub fn check(
        &mut self,
        vars: &[Variable],
        query: &Expr,
        project: &[String],
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Answer> {
        self.declarations(vars)?;
        let reset = symbol!(self.lib,yices_reset_context,(Ptr)->());
        let check = symbol!(self.lib,yices_check_context,(Ptr,Ptr)->u32);
        let stop = symbol!(self.lib,yices_stop_search,(Ptr)->());
        let ctx = self.context.0;
        unsafe { reset(ctx) };
        self.assert(ctx, query)?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(Answer {
                outcome: Outcome::Interrupted,
                values: BTreeMap::new(),
                native_model: None,
            });
        }
        let status = timed_check(ctx, stop, timeout, cancelled, || unsafe {
            check(ctx, std::ptr::null_mut())
        });
        let outcome = match status {
            3 => Outcome::Sat,
            4 => Outcome::Unsat,
            2 => Outcome::Unknown,
            5 => Outcome::Interrupted,
            _ => return Err(Self::error(&self.lib)?.into()),
        };
        let mut answer = Answer {
            outcome,
            values: BTreeMap::new(),
            native_model: None,
        };
        if answer.outcome == Outcome::Sat && !project.is_empty() {
            let model = symbol!(self.lib,yices_get_model,(Ptr,i32)->Ptr);
            let free = symbol!(self.lib,yices_free_model,(Ptr)->());
            let get = symbol!(self.lib,yices_get_value_as_term,(Ptr,i32)->i32);
            let print = symbol!(self.lib,yices_model_to_string,(Ptr,u32,u32,u32)->*mut c_char);
            let ptr = unsafe { model(ctx, 1) };
            if ptr.is_null() {
                return Err(Self::error(&self.lib)?.into());
            }
            let m = Handle(ptr, free);
            answer.native_model =
                Some(self.owned_string(unsafe { print(m.0, u32::MAX, u32::MAX, 0) })?);
            for v in project {
                let term = self
                    .declarations
                    .get(v)
                    .ok_or("projection variable is undeclared")?
                    .1;
                let value = unsafe { get(m.0, term) };
                if value >= 0 {
                    answer.values.insert(v.clone(), self.print_term(value)?);
                }
            }
        }
        Ok(answer)
    }

    fn model_from_assignments(
        &self,
        assignments: &BTreeMap<String, String>,
    ) -> Result<(Handle, Vec<i32>)> {
        let make = symbol!(self.lib,yices_model_from_map,(u32,*const i32,*const i32)->Ptr);
        let free = symbol!(self.lib,yices_free_model,(Ptr)->());
        let mut variables = Vec::new();
        let mut values = Vec::new();
        for (name, value) in assignments {
            variables.push(
                self.declarations
                    .get(name)
                    .ok_or("model variable is undeclared")?
                    .1,
            );
            values.push(self.parse(&Expr::parse(value)?)?);
        }
        let model = unsafe {
            make(
                variables.len().try_into()?,
                variables.as_ptr(),
                values.as_ptr(),
            )
        };
        if model.is_null() {
            return Err(Self::error(&self.lib)?.into());
        }
        Ok((Handle(model, free), variables))
    }

    pub fn check_modulo_model(
        &mut self,
        vars: &[Variable],
        query: &Expr,
        assignments: &BTreeMap<String, String>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<ModuloModel> {
        if !self.mcsat {
            return Err("model interpolation requires MCSAT".into());
        }
        self.declarations(vars)?;
        let context = Self::context(&self.lib, true, true)?;
        self.assert(context.0, query)?;
        let (model, terms) = self.model_from_assignments(assignments)?;
        let check =
            symbol!(self.lib,yices_check_context_with_model,(Ptr,Ptr,Ptr,u32,*const i32)->u32);
        let length = terms.len().try_into()?;
        let status = timed_check(
            context.0,
            symbol!(self.lib,yices_stop_search,(Ptr)->()),
            timeout,
            cancelled,
            || unsafe {
                check(
                    context.0,
                    std::ptr::null_mut(),
                    model.0,
                    length,
                    terms.as_ptr(),
                )
            },
        );
        let mut interpolant = None;
        let outcome = match status {
            3 => Outcome::Sat,
            4 => {
                let get = symbol!(self.lib,yices_get_model_interpolant,(Ptr)->i32);
                let t = unsafe { get(context.0) };
                if t < 0 {
                    return Err(Self::error(&self.lib)?.into());
                }
                interpolant = Some(Expr::parse(&self.print_term(t)?)?);
                Outcome::Unsat
            }
            2 => Outcome::Unknown,
            5 => Outcome::Interrupted,
            _ => return Err(Self::error(&self.lib)?.into()),
        };
        Ok(ModuloModel {
            outcome,
            interpolant,
        })
    }

    /// Returns the native existential under-approximation when supported.
    pub fn generalize(
        &mut self,
        vars: &[Variable],
        query: &Expr,
        assignments: &BTreeMap<String, String>,
        eliminate: &[String],
    ) -> Result<Expr> {
        self.declarations(vars)?;
        let (model, _) = self.model_from_assignments(assignments)?;
        let formula = self.parse(query)?;
        let eliminated = eliminate
            .iter()
            .map(|name| {
                self.declarations
                    .get(name)
                    .map(|(_, t)| *t)
                    .ok_or("unknown eliminand")
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let init = symbol!(self.lib,yices_init_term_vector,(*mut TermVector)->());
        let free = symbol!(self.lib,yices_delete_term_vector,(*mut TermVector)->());
        let generalize = symbol!(self.lib,yices_generalize_model,(Ptr,i32,u32,*const i32,u32,*mut TermVector)->i32);
        let length = eliminated.len().try_into()?;
        let mut out = TermVector {
            capacity: 0,
            size: 0,
            data: std::ptr::null_mut(),
        };
        unsafe { init(&mut out) };
        let status =
            unsafe { generalize(model.0, formula, length, eliminated.as_ptr(), 0, &mut out) };
        let result = if status < 0 {
            Err(Self::error(&self.lib)
                .unwrap_or_else(|e| e.to_string())
                .into())
        } else if out.size == 0 {
            Ok(Expr::atom("true"))
        } else {
            let terms = unsafe { std::slice::from_raw_parts(out.data, out.size as usize) };
            terms
                .iter()
                .map(|t| self.print_term(*t).and_then(|s| Expr::parse(&s)))
                .collect::<Result<Vec<_>>>()
                .map(Expr::all)
        };
        unsafe { free(&mut out) };
        result
    }

    pub fn interpolate(
        &mut self,
        vars: &[Variable],
        a: &Expr,
        b: &Expr,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Option<Expr>> {
        if !self.mcsat {
            return Err("interpolation requires MCSAT".into());
        }
        self.declarations(vars)?;
        let left = Self::context(&self.lib, true, true)?;
        let right = Self::context(&self.lib, self.nonlinear, false)?;
        self.assert(left.0, a)?;
        self.assert(right.0, b)?;
        let mut input = Interpolation {
            a: left.0,
            b: right.0,
            interpolant: -1,
            model: std::ptr::null_mut(),
        };
        let run = symbol!(self.lib,yices_check_context_with_interpolation,(*mut Interpolation,Ptr,i32)->u32);
        match timed_check(
            left.0,
            symbol!(self.lib,yices_stop_search,(Ptr)->()),
            timeout,
            cancelled,
            || unsafe { run(&mut input, std::ptr::null_mut(), 0) },
        ) {
            4 => Ok(Some(Expr::parse(&self.print_term(input.interpolant)?)?)),
            2 | 3 | 5 => Ok(None),
            _ => Err(Self::error(&self.lib)?.into()),
        }
    }
}

impl Drop for Yices {
    fn drop(&mut self) {
        if let Ok(exit) = unsafe { self.lib.get::<unsafe extern "C" fn()>(b"yices_exit\0") } {
            unsafe {
                (self.context.1)(self.context.0);
                exit();
            }
            // The context has already been disposed before tearing down the global term table.
            self.context.0 = std::ptr::null_mut();
        }
    }
}

fn timed_check(
    ctx: Ptr,
    stop: unsafe extern "C" fn(Ptr),
    timeout: Duration,
    cancelled: &AtomicBool,
    check: impl FnOnce() -> u32,
) -> u32 {
    if cancelled.load(Ordering::Relaxed) {
        return 5;
    }
    let raw = ctx as usize;
    std::thread::scope(|scope| {
        let (done, monitor) = mpsc::channel::<()>();
        let watch = scope.spawn(move || {
            let deadline = Instant::now() + timeout;
            loop {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(25));
                if !matches!(
                    monitor.recv_timeout(wait),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    return;
                }
                if Instant::now() >= deadline || cancelled.load(Ordering::Relaxed) {
                    unsafe { stop(raw as Ptr) };
                    return;
                }
            }
        });
        let status = check();
        let _ = done.send(());
        let _ = watch.join();
        status
    })
}
