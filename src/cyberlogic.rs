use crate::{
    Result,
    evidence::{Digest, Principal, Signed, id},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Term {
    Symbol(String),
    Bound(u32),
    Eigen(u32),
    Apply(String, Vec<Term>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Formula {
    Atom(String, Vec<Term>),
    True,
    False,
    And(Box<Formula>, Box<Formula>),
    Or(Box<Formula>, Box<Formula>),
    Implies(Box<Formula>, Box<Formula>),
    Forall(Box<Formula>),
    Exists(Box<Formula>),
    Attests(Principal, Box<Formula>),
    Knows(BTreeSet<Principal>, Box<Formula>),
}

impl Formula {
    fn terms(&self, depth: u32, f: &mut impl FnMut(&Term, u32) -> Term) -> Self {
        use Formula::*;
        let pair = |a: &Formula, b: &Formula, f: &mut _| {
            (Box::new(a.terms(depth, f)), Box::new(b.terms(depth, f)))
        };
        match self {
            Atom(p, args) => Atom(p.clone(), args.iter().map(|t| t.map(depth, f)).collect()),
            True | False => self.clone(),
            And(a, b) => {
                let (a, b) = pair(a, b, f);
                And(a, b)
            }
            Or(a, b) => {
                let (a, b) = pair(a, b, f);
                Or(a, b)
            }
            Implies(a, b) => {
                let (a, b) = pair(a, b, f);
                Implies(a, b)
            }
            Forall(a) => Forall(Box::new(a.terms(depth + 1, f))),
            Exists(a) => Exists(Box::new(a.terms(depth + 1, f))),
            Attests(k, a) => Attests(*k, Box::new(a.terms(depth, f))),
            Knows(k, a) => Knows(k.clone(), Box::new(a.terms(depth, f))),
        }
    }
    pub fn instantiate(&self, value: &Term) -> Self {
        self.terms(0, &mut |t, depth| match t {
            Term::Bound(i) if *i == depth => value.clone(),
            Term::Bound(i) if *i > depth => Term::Bound(i - 1),
            t => t.clone(),
        })
    }
    fn scoped(&self, eigen: &BTreeSet<u32>) -> bool {
        let mut ok = true;
        self.terms(0, &mut |t, depth| {
            ok &= match t {
                Term::Bound(i) => *i < depth,
                Term::Eigen(i) => eigen.contains(i),
                _ => true,
            };
            t.clone()
        });
        ok
    }
}

impl Term {
    fn map(&self, depth: u32, f: &mut impl FnMut(&Term, u32) -> Term) -> Self {
        match self {
            Self::Apply(fun, args) => {
                Self::Apply(fun.clone(), args.iter().map(|t| t.map(depth, f)).collect())
            }
            _ => f(self, depth),
        }
    }
    fn ground_in(&self, eigen: &BTreeSet<u32>) -> bool {
        Formula::Atom(String::new(), vec![self.clone()]).scoped(eigen)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Rule {
    Assume,
    True,
    False(Digest),
    And(Digest, Digest),
    AndLeft(Digest),
    AndRight(Digest),
    OrLeft(Digest),
    OrRight(Digest),
    OrCases(Digest, Digest, Digest),
    Imply(Digest),
    Apply(Digest, Digest),
    Forall(u32, Digest),
    Instantiate(Digest, Term),
    Exists(Term, Digest),
    Witness(Digest, u32, Digest),
    Attest(Digest),
    AttestBind(Digest, Digest),
    External(Signed<Formula>),
    Knowledge(Digest),
    UseKnowledge(Digest),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Node {
    pub claim: Formula,
    pub rule: Rule,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Bundle {
    pub nodes: BTreeMap<Digest, Node>,
}

impl Bundle {
    pub fn add(&mut self, claim: Formula, rule: Rule) -> Result<Digest> {
        let node = Node { claim, rule };
        let hash = id(&node)?;
        self.nodes.insert(hash, node);
        Ok(hash)
    }
    pub fn check(&self, root: Digest, goal: &Formula, policy: &[Formula]) -> Result<()> {
        let mut checker = Checker {
            bundle: self,
            visited: 0,
            memo: BTreeSet::new(),
        };
        if policy.iter().any(|f| !f.scoped(&BTreeSet::new())) {
            return Err("free variable in policy".into());
        }
        checker.expect(root, goal, policy, &BTreeSet::new(), None, 0)
    }
}

struct Checker<'a> {
    bundle: &'a Bundle,
    visited: usize,
    memo: BTreeSet<Digest>,
}

impl Checker<'_> {
    fn claim(&self, hash: Digest) -> Result<Formula> {
        Ok(self
            .bundle
            .nodes
            .get(&hash)
            .ok_or("missing proof node")?
            .claim
            .clone())
    }

    fn expect(
        &mut self,
        hash: Digest,
        goal: &Formula,
        ctx: &[Formula],
        eigen: &BTreeSet<u32>,
        allowed: Option<&BTreeSet<Principal>>,
        depth: usize,
    ) -> Result<()> {
        if self.claim(hash)? != *goal || !goal.scoped(eigen) {
            return Err("proof conclusion or variable scope mismatch".into());
        }
        let cache_key = id(&(hash, ctx, eigen, allowed))?;
        if self.memo.contains(&cache_key) {
            return Ok(());
        }
        self.visited += 1;
        if depth > 128 || self.visited > 100_000 {
            return Err("proof check budget exhausted".into());
        }
        let node = &self.bundle.nodes[&hash];
        if id(node)? != hash {
            return Err("proof node digest mismatch".into());
        }
        let rule = node.rule.clone();
        let next = |this: &mut Self, p, g: &Formula, c: &[Formula]| {
            this.expect(p, g, c, eigen, allowed, depth + 1)
        };
        let under = |f: &Formula| {
            let mut c = ctx.to_vec();
            c.push(f.clone());
            c
        };
        use Formula as F;
        use Rule as R;
        match (rule, goal) {
            (R::Assume, _) if ctx.contains(goal) => {}
            (R::True, F::True) => {}
            (R::False(p), _) => next(self, p, &F::False, ctx)?,
            (R::And(l, r), F::And(a, b)) => {
                next(self, l, a, ctx)?;
                next(self, r, b, ctx)?;
            }
            (R::AndLeft(p), _) => {
                let g = self.claim(p)?;
                if !matches!(&g,F::And(a,_) if **a == *goal) {
                    return Err("invalid conjunction projection".into());
                }
                next(self, p, &g, ctx)?;
            }
            (R::AndRight(p), _) => {
                let g = self.claim(p)?;
                if !matches!(&g,F::And(_,b) if **b == *goal) {
                    return Err("invalid conjunction projection".into());
                }
                next(self, p, &g, ctx)?;
            }
            (R::OrLeft(p), F::Or(a, _)) => next(self, p, a, ctx)?,
            (R::OrRight(p), F::Or(_, b)) => next(self, p, b, ctx)?,
            (R::OrCases(p, l, r), _) => {
                let g = self.claim(p)?;
                let F::Or(a, b) = &g else {
                    return Err("invalid disjunction elimination".into());
                };
                next(self, p, &g, ctx)?;
                next(self, l, goal, &under(a))?;
                next(self, r, goal, &under(b))?;
            }
            (R::Imply(p), F::Implies(a, b)) => next(self, p, b, &under(a))?,
            (R::Apply(p, arg), _) => {
                let a = self.claim(arg)?;
                next(
                    self,
                    p,
                    &F::Implies(Box::new(a.clone()), Box::new(goal.clone())),
                    ctx,
                )?;
                next(self, arg, &a, ctx)?;
            }
            (R::Forall(n, p), F::Forall(a)) if !eigen.contains(&n) => {
                let mut scope = eigen.clone();
                scope.insert(n);
                self.expect(
                    p,
                    &a.instantiate(&Term::Eigen(n)),
                    ctx,
                    &scope,
                    allowed,
                    depth + 1,
                )?;
            }
            (R::Instantiate(p, t), _) if t.ground_in(eigen) => {
                let g = self.claim(p)?;
                if !matches!(&g,F::Forall(a) if a.instantiate(&t)==*goal) {
                    return Err("invalid universal instantiation".into());
                }
                next(self, p, &g, ctx)?;
            }
            (R::Exists(t, p), F::Exists(a)) if t.ground_in(eigen) => {
                next(self, p, &a.instantiate(&t), ctx)?
            }
            (R::Witness(p, n, q), _) if !eigen.contains(&n) => {
                let g = self.claim(p)?;
                let F::Exists(a) = &g else {
                    return Err("invalid existential elimination".into());
                };
                next(self, p, &g, ctx)?;
                let mut scope = eigen.clone();
                scope.insert(n);
                self.expect(
                    q,
                    goal,
                    &under(&a.instantiate(&Term::Eigen(n))),
                    &scope,
                    allowed,
                    depth + 1,
                )?;
            }
            (R::Attest(p), F::Attests(_, a)) => next(self, p, a, ctx)?,
            (R::AttestBind(p, q), F::Attests(k, _)) => {
                let g = self.claim(p)?;
                let F::Attests(signer, a) = &g else {
                    return Err("invalid attestation elimination".into());
                };
                if k != signer {
                    return Err("attestation signer mismatch".into());
                }
                next(self, p, &g, ctx)?;
                next(self, q, goal, &under(a))?;
            }
            (R::External(e), F::Attests(k, a))
                if *k == e.author
                    && **a == e.value
                    && matches!(&e.value, F::Atom(..))
                    && e.value.scoped(&BTreeSet::new())
                    && allowed.is_none_or(|principals| principals.contains(k)) =>
            {
                e.verify("claim")?
            }
            (R::Knowledge(p), F::Knows(keys, a)) => {
                let restricted: Vec<_> = ctx
                    .iter()
                    .filter(|f| matches!(f,F::Knows(k,_) if k.is_subset(keys)))
                    .cloned()
                    .collect();
                let limit = allowed.map_or_else(
                    || keys.clone(),
                    |outer| outer.intersection(keys).copied().collect(),
                );
                self.expect(p, a, &restricted, eigen, Some(&limit), depth + 1)?;
            }
            (R::UseKnowledge(p), _) => {
                let g = self.claim(p)?;
                if !matches!(&g,F::Knows(_,a) if **a==*goal) {
                    return Err("invalid knowledge elimination".into());
                }
                next(self, p, &g, ctx)?;
            }
            _ => return Err("invalid Cyberlogic rule".into()),
        }
        self.memo.insert(cache_key);
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Query {
    pub goal: Formula,
    pub policy: Vec<Formula>,
    #[serde(default)]
    pub attestations: Vec<Signed<Formula>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Proof {
    pub root: Digest,
    pub bundle: Bundle,
}

/// Searches a bounded first-order universe. A missing proof denotes incomplete search.
pub fn search(query: &Query, budget: usize, depth: usize) -> Result<Option<Proof>> {
    let mut search = Search {
        bundle: Bundle::default(),
        remaining: budget,
        attestations: &query.attestations,
        active: BTreeSet::new(),
        memo: BTreeMap::new(),
    };
    let mut context = BTreeMap::new();
    for p in &query.policy {
        context.insert(p.clone(), search.bundle.add(p.clone(), Rule::Assume)?);
    }
    let root = search.prove(&query.goal, &context, &BTreeSet::new(), None, depth)?;
    let Some(root) = root else {
        return Ok(None);
    };
    search.bundle.check(root, &query.goal, &query.policy)?;
    Ok(Some(Proof {
        root,
        bundle: search.bundle,
    }))
}

struct Search<'a> {
    bundle: Bundle,
    remaining: usize,
    attestations: &'a [Signed<Formula>],
    active: BTreeSet<Digest>,
    memo: BTreeMap<Digest, Digest>,
}
type Context = BTreeMap<Formula, Digest>;

impl Search<'_> {
    fn prove(
        &mut self,
        goal: &Formula,
        ctx: &Context,
        scope: &BTreeSet<u32>,
        allowed: Option<&BTreeSet<Principal>>,
        depth: usize,
    ) -> Result<Option<Digest>> {
        if depth == 0 || self.remaining == 0 || !goal.scoped(scope) {
            return Ok(None);
        }
        if let Some(p) = ctx.get(goal) {
            return Ok(Some(*p));
        }
        let key = id(&(goal, ctx, scope, allowed))?;
        if let Some(p) = self.memo.get(&key) {
            return Ok(Some(*p));
        }
        if !self.active.insert(key) {
            return Ok(None);
        }
        self.remaining -= 1;
        let result = self.reduce(goal, ctx, scope, allowed, depth - 1)?;
        self.active.remove(&key);
        if let Some(p) = result {
            self.memo.insert(key, p);
        }
        Ok(result)
    }
    fn reduce(
        &mut self,
        goal: &Formula,
        ctx: &Context,
        scope: &BTreeSet<u32>,
        allowed: Option<&BTreeSet<Principal>>,
        depth: usize,
    ) -> Result<Option<Digest>> {
        use Formula as F;
        use Rule as R;
        let mut universe = BTreeSet::from([Term::Symbol("unit".into())]);
        universe.extend(scope.iter().copied().map(Term::Eigen));
        for f in std::iter::once(goal)
            .chain(ctx.keys())
            .chain(self.attestations.iter().map(|a| &a.value))
        {
            f.terms(0, &mut |t, _| {
                if matches!(t, Term::Symbol(_)) {
                    universe.insert(t.clone());
                }
                t.clone()
            });
        }
        let mut rule = None;
        match goal {
            F::True => rule = Some(R::True),
            F::And(a, b) => {
                if let Some(l) = self.prove(a, ctx, scope, allowed, depth)?
                    && let Some(r) = self.prove(b, ctx, scope, allowed, depth)?
                {
                    rule = Some(R::And(l, r));
                }
            }
            F::Or(a, b) => {
                if let Some(p) = self.prove(a, ctx, scope, allowed, depth)? {
                    rule = Some(R::OrLeft(p));
                } else if let Some(p) = self.prove(b, ctx, scope, allowed, depth)? {
                    rule = Some(R::OrRight(p));
                }
            }
            F::Implies(a, b) => {
                let mut context = ctx.clone();
                context.insert((**a).clone(), self.bundle.add((**a).clone(), R::Assume)?);
                if let Some(p) = self.prove(b, &context, scope, allowed, depth)? {
                    rule = Some(R::Imply(p));
                }
            }
            F::Forall(a) => {
                let n = scope.last().map_or(0, |n| n + 1);
                let mut inner = scope.clone();
                inner.insert(n);
                if let Some(p) =
                    self.prove(&a.instantiate(&Term::Eigen(n)), ctx, &inner, allowed, depth)?
                {
                    rule = Some(R::Forall(n, p));
                }
            }
            F::Exists(a) => {
                for t in &universe {
                    if let Some(p) = self.prove(&a.instantiate(t), ctx, scope, allowed, depth)? {
                        rule = Some(R::Exists(t.clone(), p));
                        break;
                    }
                }
            }
            F::Attests(k, a) => {
                if let Some(e) = self.attestations.iter().find(|e| {
                    e.author == *k
                        && e.value == **a
                        && matches!(e.value, F::Atom(..))
                        && e.value.scoped(&BTreeSet::new())
                        && allowed.is_none_or(|s| s.contains(k))
                        && e.verify("claim").is_ok()
                }) {
                    rule = Some(R::External(e.clone()));
                } else if let Some(p) = self.prove(a, ctx, scope, allowed, depth)? {
                    rule = Some(R::Attest(p));
                } else {
                    for (f, &p) in ctx {
                        if let F::Attests(s, b) = f
                            && s == k
                        {
                            let mut inner = ctx.clone();
                            inner.insert((**b).clone(), self.bundle.add((**b).clone(), R::Assume)?);
                            if let Some(q) = self.prove(goal, &inner, scope, allowed, depth)? {
                                rule = Some(R::AttestBind(p, q));
                                break;
                            }
                        }
                    }
                }
            }
            F::Knows(keys, a) => {
                let mut inner = Context::new();
                for f in ctx
                    .keys()
                    .filter(|f| matches!(f,F::Knows(k,_) if k.is_subset(keys)))
                {
                    inner.insert(f.clone(), self.bundle.add(f.clone(), R::Assume)?);
                }
                let limit = allowed.map_or_else(
                    || keys.clone(),
                    |outer| outer.intersection(keys).copied().collect(),
                );
                if let Some(p) = self.prove(a, &inner, scope, Some(&limit), depth)? {
                    rule = Some(R::Knowledge(p));
                }
            }
            _ => {}
        }
        if let Some(rule) = rule {
            return Ok(Some(self.bundle.add(goal.clone(), rule)?));
        }
        for (f, &p) in ctx {
            if self.remaining == 0 {
                break;
            }
            let mut derived = Vec::new();
            match f {
                F::False => return Ok(Some(self.bundle.add(goal.clone(), R::False(p))?)),
                F::And(a, b) => derived.extend([
                    ((**a).clone(), R::AndLeft(p)),
                    ((**b).clone(), R::AndRight(p)),
                ]),
                F::Knows(_, a) => derived.push(((**a).clone(), R::UseKnowledge(p))),
                F::Or(a, b) => {
                    let mut left = ctx.clone();
                    left.insert((**a).clone(), self.bundle.add((**a).clone(), R::Assume)?);
                    let mut right = ctx.clone();
                    right.insert((**b).clone(), self.bundle.add((**b).clone(), R::Assume)?);
                    if let Some(l) = self.prove(goal, &left, scope, allowed, depth)?
                        && let Some(r) = self.prove(goal, &right, scope, allowed, depth)?
                    {
                        return Ok(Some(self.bundle.add(goal.clone(), R::OrCases(p, l, r))?));
                    }
                }
                F::Exists(a) => {
                    let n = scope.last().map_or(0, |n| n + 1);
                    let mut extended = scope.clone();
                    extended.insert(n);
                    let mut inner = ctx.clone();
                    let witness = a.instantiate(&Term::Eigen(n));
                    inner.insert(witness.clone(), self.bundle.add(witness, R::Assume)?);
                    if let Some(q) = self.prove(goal, &inner, &extended, allowed, depth)? {
                        return Ok(Some(self.bundle.add(goal.clone(), R::Witness(p, n, q))?));
                    }
                }
                F::Forall(a) => {
                    for t in &universe {
                        derived.push((a.instantiate(t), R::Instantiate(p, t.clone())));
                    }
                }
                F::Implies(a, b) if !ctx.contains_key(b.as_ref()) => {
                    if let Some(q) = self.prove(a, ctx, scope, allowed, depth)? {
                        derived.push(((**b).clone(), R::Apply(p, q)));
                    }
                }
                _ => {}
            }
            for (c, rule) in derived {
                if ctx.contains_key(&c) {
                    continue;
                }
                let q = self.bundle.add(c.clone(), rule)?;
                let mut inner = ctx.clone();
                inner.insert(c, q);
                if let Some(r) = self.prove(goal, &inner, scope, allowed, depth)? {
                    return Ok(Some(r));
                }
            }
        }
        Ok(None)
    }
}
