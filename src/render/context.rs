//! Live-Python render context machinery.
//!
//! The renderer operates on the live `django.template.context.Context`
//! instance itself (never a copy): `ContextDict` write-back via `__exit__`,
//! `context.autoescape` mutation by `{% autoescape %}`, `flatten()`, and
//! `render_context` scoping all behave exactly as stock Django.
//!
//! `get_item` mirrors `BaseContext.__getitem__` (`key in d` then `d[key]`,
//! top layer first). A snapshot of the `dicts` list accelerates the walk; it
//! holds references to the live layer objects (content mutations are visible)
//! and is only invalidated when layers are pushed/popped.

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList};

use crate::render::value::helpers;

/// Inline-first snapshot of `context.dicts` layers (zero heap allocation for
/// typical 1–4 layer stacks, spilling seamlessly to a `Vec` when deeper).
enum SnapVec<'py> {
    Inline {
        buf: [Option<Bound<'py, PyAny>>; 4],
        len: usize,
    },
    Heap(Vec<Bound<'py, PyAny>>),
}

impl<'py> SnapVec<'py> {
    fn from_list(dicts: &Bound<'py, PyList>) -> PyResult<Self> {
        let n = dicts.len();
        if n <= 4 {
            let mut buf: [Option<Bound<'py, PyAny>>; 4] = [None, None, None, None];
            for (i, slot) in buf.iter_mut().take(n).enumerate() {
                *slot = Some(dicts.get_item(i)?);
            }
            Ok(Self::Inline { buf, len: n })
        } else {
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                v.push(dicts.get_item(i)?);
            }
            Ok(Self::Heap(v))
        }
    }

    #[inline]
    fn push(&mut self, item: Bound<'py, PyAny>) {
        match self {
            Self::Inline { buf, len } if *len < 4 => {
                buf[*len] = Some(item);
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(8);
                for slot in buf.iter_mut().take(*len) {
                    if let Some(x) = slot.take() {
                        v.push(x);
                    }
                }
                v.push(item);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(item),
        }
    }

    #[inline]
    fn pop(&mut self) {
        match self {
            Self::Inline { buf, len } if *len > 0 => {
                *len -= 1;
                buf[*len] = None;
            }
            Self::Inline { .. } => {}
            Self::Heap(v) => {
                v.pop();
            }
        }
    }

    #[inline]
    fn for_each_rev<R>(
        &self,
        mut f: impl FnMut(&Bound<'py, PyAny>) -> PyResult<Option<R>>,
    ) -> PyResult<Option<R>> {
        match self {
            Self::Inline { buf, len } => {
                for slot in buf[..*len].iter().rev() {
                    if let Some(d) = slot {
                        if let Some(r) = f(d)? {
                            return Ok(Some(r));
                        }
                    }
                }
                Ok(None)
            }
            Self::Heap(v) => {
                for d in v.iter().rev() {
                    if let Some(r) = f(d)? {
                        return Ok(Some(r));
                    }
                }
                Ok(None)
            }
        }
    }
}

pub struct Rctx<'py> {
    /// The live `django.template.context.Context`.
    pub ctx: Bound<'py, PyAny>,
    /// Engine of the rendering template (constant for the whole render tree).
    pub engine: Bound<'py, PyAny>,
    /// Live `context.dicts`.
    dicts: Bound<'py, PyList>,
    /// Cached `(render_context, render_context.dicts)`, fetched on first
    /// use per render. Stock binds `render_context` once in
    /// `Context.__init__` and mutates it in place (push/pop append to its
    /// `dicts`), so one fetch per render suffices; nodelists that never
    /// touch `render_context` skip both getattr calls entirely.
    rc: std::cell::RefCell<Option<(Bound<'py, PyAny>, Bound<'py, PyList>)>>,
    /// Cached `stock_protocol_types` verdict for this render's context
    /// (see `try_render_child_inline`); first include computes, later ones
    /// reuse. The two objects are fixed for the render's lifetime.
    pub(crate) stock_ok: std::cell::OnceCell<bool>,
    /// Cached `django.template.context.ContextDict` type pointer.
    ctx_dict_ptr: *mut pyo3::ffi::PyTypeObject,
    /// Cached `django.utils.safestring.SafeString` type pointer.
    pub(crate) safe_string_ptr: *mut pyo3::ffi::PyTypeObject,
    /// Cached `django.template.context.BaseContext` type pointer.
    pub(crate) basectx_ptr: *mut pyo3::ffi::PyTypeObject,
    /// True when `ctx` is an exact `django.template.context.Context`.
    pub(crate) is_stock_ctx: bool,
    /// Snapshot of `dicts` entries for fast walks; invalidated by push/pop.
    snapshot: SnapVec<'py>,
    /// Debug rendering info of the template owning `nodes` being rendered:
    /// `(source, origin)`; `None` when `engine.debug` is false. Used to port
    /// `Node.render_annotated`'s `template_debug` annotation to Rust nodes.
    pub dbg: Option<(String, Py<PyAny>)>,
    /// Per-render cache of `not settings.USE_THOUSAND_SEPARATOR`: when true,
    /// stock's `numberformat.format` fast path returns every exact `int`
    /// unchanged (locale-independent `str(int)` output), so
    /// `render_value_in_context` may stringify ints natively.
    pub plain_int_str: Option<bool>,
    /// Native per-iteration counter slots of the enclosing `{% for %}`
    /// loops (innermost last), read by rewritten `Node::FlVar` output
    /// nodes. Pushed/popped by `do_for` around its iteration loop.
    pub forstack: Vec<ForState>,
    /// Per-render cache of `(rc_frame_ptr, state_id, CycleCounter)` for
    /// `{% cycle %}` / `{% resetcycle %}` (zero alloc when unused).
    pub(crate) cycle_cache: Vec<(usize, usize, Py<crate::tags::cycle::CycleCounter>)>,
    /// Per-render cache of `(state_id, Template)` for constant-name
    /// `{% include %}` tags (mirrors `render_context.dicts[0][state_id][name]`,
    /// which is immutable for the render's lifetime).
    pub(crate) include_cache: Vec<(usize, Py<PyAny>)>,
    /// True once `context.template` has been observed non-None in this render.
    pub(crate) ctx_tmpl_bound: std::cell::Cell<bool>,
    /// Per-render caches of `context.autoescape` / `use_l10n` / `use_tz`
    /// (read on every variable output). Only `{% autoescape %}` (which
    /// updates the cache itself) and Python code holding the context can
    /// change them; callers invalidate after bridged nodes and the
    /// Python-reentrant loader tags (`invalidate_flags`).
    ae_cache: std::cell::Cell<Option<bool>>,
    l10n_cache: std::cell::Cell<Option<Option<bool>>>,
    tz_cache: std::cell::Cell<Option<Option<bool>>>,
}

/// One active `{% for %}` loop's counter state (0-based index, item count).
#[derive(Clone, Copy)]
pub struct ForState {
    pub i: i64,
    pub len: i64,
}

impl<'py> Rctx<'py> {
    /// Bind to a live Context whose `render_context.push_state(template)` has
    /// happened (caller guarantees `context.template` is the rendering Rust
    /// template). `engine` is that template's engine.
    pub fn new(
        ctx: Bound<'py, PyAny>,
        engine: Bound<'py, PyAny>,
    ) -> PyResult<Self> {
        let is_stock_ctx = exact_stock_context(ctx.py(), &ctx)?;
        Self::new_with_stock(ctx, engine, is_stock_ctx)
    }

    pub fn new_with_stock(
        ctx: Bound<'py, PyAny>,
        engine: Bound<'py, PyAny>,
        is_stock_ctx: bool,
    ) -> PyResult<Self> {
        let py = ctx.py();
        let dicts = ctx
            .getattr(pyo3::intern!(py, "dicts"))?
            .cast_into::<PyList>()?;
        let snapshot = SnapVec::from_list(&dicts)?;
        let h = helpers(py)?;
        let ctx_dict_ptr = h.context_dict.as_ptr().cast::<pyo3::ffi::PyTypeObject>();
        let safe_string_ptr = h.safe_string.as_ptr().cast::<pyo3::ffi::PyTypeObject>();
        let basectx_ptr = h.basectx_type.as_ptr().cast::<pyo3::ffi::PyTypeObject>();
        Ok(Self {
            ctx,
            engine,
            snapshot,
            dicts,
            rc: std::cell::RefCell::new(None),
            stock_ok: std::cell::OnceCell::new(),
            ctx_dict_ptr,
            safe_string_ptr,
            basectx_ptr,
            is_stock_ctx,
            dbg: None,
            plain_int_str: None,
            forstack: Vec::new(),
            cycle_cache: Vec::new(),
            include_cache: Vec::new(),
            ctx_tmpl_bound: std::cell::Cell::new(false),
            ae_cache: std::cell::Cell::new(None),
            l10n_cache: std::cell::Cell::new(None),
            tz_cache: std::cell::Cell::new(None),
        })
    }

    /// Cached `plain_int_str` decision for direct int renders (`FlVar`):
    /// exact-int dict entries stringify as `str(int)` under stock's
    /// numberformat fast path unless grouping is enabled.
    pub fn int_str_is_plain(&mut self) -> PyResult<bool> {
        if let Some(v) = self.plain_int_str {
            return Ok(v);
        }
        let py = self.py();
        let v = !helpers(py)?
            .settings
            .bind(py)
            .getattr(pyo3::intern!(py, "USE_THOUSAND_SEPARATOR"))?
            .is_truthy()?;
        self.plain_int_str = Some(v);
        Ok(v)
    }

    /// Re-snapshot after any push/pop so the cached walk sees the new stack.
    pub fn invalidate(&mut self) -> PyResult<()> {
        self.dicts = self
            .ctx
            .getattr(pyo3::intern!(self.py(), "dicts"))?
            .cast_into::<PyList>()?;
        self.snapshot = SnapVec::from_list(&self.dicts)?;
        Ok(())
    }

    /// `context.autoescape` (live attribute; the autoescape tag sets it).
    pub fn autoescape(&self) -> PyResult<bool> {
        if let Some(v) = self.ae_cache.get() {
            return Ok(v);
        }
        let v = self
            .ctx
            .getattr(pyo3::intern!(self.py(), "autoescape"))?
            .is_truthy()?;
        self.ae_cache.set(Some(v));
        Ok(v)
    }

    /// Record a known `context.autoescape` value (the autoescape tag just
    /// assigned it).
    pub fn set_autoescape_cache(&self, v: Option<bool>) {
        self.ae_cache.set(v);
    }

    /// `context.use_l10n` (None unless explicitly set).
    pub fn use_l10n(&self) -> PyResult<Option<bool>> {
        if let Some(v) = self.l10n_cache.get() {
            return Ok(v);
        }
        let v = opt_bool(&self.ctx, pyo3::intern!(self.py(), "use_l10n"))?;
        self.l10n_cache.set(Some(v));
        Ok(v)
    }

    pub fn use_tz(&self) -> PyResult<Option<bool>> {
        if let Some(v) = self.tz_cache.get() {
            return Ok(v);
        }
        let v = opt_bool(&self.ctx, pyo3::intern!(self.py(), "use_tz"))?;
        self.tz_cache.set(Some(v));
        Ok(v)
    }

    /// Drop the cached context flags: Python code holding the context
    /// (bridged nodes, Python-rendered templates/blocks) may have assigned
    /// them.
    pub fn invalidate_flags(&self) {
        self.ae_cache.set(None);
        self.l10n_cache.set(None);
        self.tz_cache.set(None);
        self.ctx_tmpl_bound.set(false);
    }

    #[must_use]
    pub fn py(&self) -> Python<'py> {
        self.ctx.py()
    }

    /// Port of `BaseContext.__getitem__`: top layer first, `key in d`
    /// containment, then `d[key]`. Returns `None` on miss (`KeyError`).
    pub fn get_item(&self, key: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        self.get_item_key(&pyo3::types::PyString::new(self.py(), key))
    }

    /// `get_item` with a prebuilt (interned) key. Exact `dict` /
    /// `ContextDict` layers take one dict probe instead of `in` + `[]`.
    pub fn get_item_key(
        &self,
        key: &Bound<'py, pyo3::types::PyString>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let ctx_dict = self.ctx_dict_ptr;
        self.snapshot.for_each_rev(|d| {
            if d.is_exact_instance_of::<PyDict>()
                || std::ptr::eq(d.get_type().as_ptr().cast(), ctx_dict)
            {
                // SAFETY: both types are `dict` or a plain subclass of it.
                let dict = unsafe { d.cast_unchecked::<PyDict>() };
                return dict.get_item(key);
            }
            if d.contains(key)? {
                return Ok(Some(d.get_item(key)?));
            }
            Ok(None)
        })
    }
    /// Native root `Context.__getitem__`: same snapshot walk as `get_item`,
    /// but a benign miss (or a layer raising one of the five exception
    /// classes tier 1 of `_resolve_lookup` swallows) yields `Ok(None)` so
    /// callers fall through to the attribute/list-index tiers exactly like
    /// stock's `KeyError` fall-through; any other error propagates.
    pub fn get_item_root(
        &self,
        key: &Bound<'py, pyo3::types::PyString>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let py = self.py();
        let benign = |e: &pyo3::PyErr| {
            use pyo3::exceptions::{
                PyAttributeError, PyIndexError, PyKeyError, PyTypeError, PyValueError,
            };
            crate::filters::is_err::<PyTypeError>(py, e)
                || crate::filters::is_err::<PyAttributeError>(py, e)
                || crate::filters::is_err::<PyKeyError>(py, e)
                || crate::filters::is_err::<PyValueError>(py, e)
                || crate::filters::is_err::<PyIndexError>(py, e)
        };
        let ctx_dict = self.ctx_dict_ptr;
        // `Some(Some(v))` = hit, `Some(None)` = benign error (stop walk),
        // `None` = layer miss (continue).
        let res = self.snapshot.for_each_rev(|d| {
            if d.is_exact_instance_of::<PyDict>()
                || std::ptr::eq(d.get_type().as_ptr().cast(), ctx_dict)
            {
                // SAFETY: both types are `dict` or a plain subclass of it.
                let dict = unsafe { d.cast_unchecked::<PyDict>() };
                return match dict.get_item(key) {
                    Ok(Some(v)) => Ok(Some(Some(v))),
                    Ok(None) => Ok(None),
                    Err(e) if benign(&e) => Ok(Some(None)),
                    Err(e) => Err(e),
                };
            }
            match d.contains(key) {
                Ok(true) => match d.get_item(key) {
                    Ok(v) => Ok(Some(Some(v))),
                    Err(e) if benign(&e) => Ok(Some(None)),
                    Err(e) => Err(e),
                },
                Ok(false) => Ok(None),
                Err(e) if benign(&e) => Ok(Some(None)),
                Err(e) => Err(e),
            }
        })?;
        Ok(res.flatten())
    }


    /// `context[key] = value` → `self.dicts[-1][key] = value`.
    pub fn set_item(&self, key: &str, value: &Bound<'py, PyAny>) -> PyResult<()> {
        let n = self.dicts.len();
        if n > 0 {
            self.dicts.get_item(n - 1)?.set_item(key, value)?;
        }
        Ok(())
    }

    /// `set_item` with a prebuilt (interned) key.
    pub fn set_item_key(&self, key: &Bound<'py, pyo3::types::PyString>, value: &Bound<'py, PyAny>) -> PyResult<()> {
        let n = self.dicts.len();
        if n > 0 {
            self.dicts.get_item(n - 1)?.set_item(key, value)?;
        }
        Ok(())
    }

    /// Real `context.push(dict)` (returns the `ContextDict` for scoped use).
    pub fn push(&self, d: Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        self.ctx.call_method1("push", (d,))
    }

    /// Real `context.pop()`.
    pub fn pop(&self) -> PyResult<()> {
        self.ctx.call_method0("pop")?;
        Ok(())
    }

    /// Native scoped layer push: appends `d` (or a fresh dict for `None`,
    /// like `context.push()`) to the live `context.dicts` and to the
    /// snapshot, which is exactly what `ContextDict.__init__` does. Only
    /// taken when `ctx` is an exact `django.template.context.Context` (a
    /// subclass may override `push`/`pop`) and the cached `dicts` list is
    /// still the live one; otherwise returns `false` and the caller must
    /// use the Python `push` path.
    pub fn push_layer(&mut self, d: Option<&Bound<'py, PyAny>>) -> PyResult<bool> {
        let py = self.py();
        if !self.is_stock_ctx {
            return Ok(false);
        }
        let dicts = self
            .ctx
            .getattr(pyo3::intern!(py, "dicts"))?
            .cast_into::<PyList>()?;
        if dicts.as_ptr() != self.dicts.as_ptr() {
            return Ok(false);
        }
        let layer = match d {
            Some(d) => d.clone(),
            None => PyDict::new(py).into_any(),
        };
        dicts.append(&layer)?;
        self.snapshot.push(layer);
        Ok(true)
    }

    /// Counterpart of `push_layer`: pop the top layer natively. Returns
    /// `false` when the fast path is unavailable (type or list identity
    /// changed, or the stack is at the builtin layer — stock `pop` would
    /// raise `ContextPopException` there); the caller decides what the
    /// stock-equivalent fallback is.
    pub fn pop_layer(&mut self) -> PyResult<bool> {
        let py = self.py();
        if !self.is_stock_ctx {
            return Ok(false);
        }
        let dicts = self
            .ctx
            .getattr(pyo3::intern!(py, "dicts"))?
            .cast_into::<PyList>()?;
        if dicts.as_ptr() != self.dicts.as_ptr() || dicts.len() < 2 {
            return Ok(false);
        }
        dicts.del_item(dicts.len() - 1)?;
        self.snapshot.pop();
        Ok(true)
    }

    // ---- render_context helpers (RenderContext: top-dict-only semantics) --

    /// `context.render_context`, fetched-and-cached on first use this render
    /// (see the `rc` field docs).
    pub fn render_context(&self) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.rc_pair()?.0)
    }

    /// Populate-on-demand and return clones of `(rc, rc.dicts)`. The tuple
    /// is cached for the render's lifetime: stock mutates `render_context`
    /// in place (frames are appended to the same `dicts` list), so the pair
    /// stays live across any push/pop.
    pub(crate) fn rc_pair(&self) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyList>)> {
        {
            let slot = self.rc.borrow();
            if let Some((rc, rc_dicts)) = slot.as_ref() {
                return Ok((rc.clone(), rc_dicts.clone()));
            }
        }
        let rc = self.ctx.getattr(pyo3::intern!(self.py(), "render_context"))?;
        let rc_dicts = rc
            .getattr(pyo3::intern!(self.py(), "dicts"))?
            .cast_into::<PyList>()?;
        let pair = (rc, rc_dicts);
        *self.rc.borrow_mut() = Some(pair.clone());
        Ok(pair)
    }

    /// The top frame of `render_context.dicts` — `RenderContext` lookups
    /// (`__contains__`, `get`, `__getitem__`, `__setitem__`, `setdefault`)
    /// all see only this dict.
    pub fn rc_frame(&self) -> PyResult<Bound<'py, PyAny>> {
        let (_, rc_dicts) = self.rc_pair()?;
        let n = rc_dicts.len();
        if n == 0 {
            return Err(pyo3::exceptions::PyIndexError::new_err(
                "render_context has no frame",
            ));
        }
        rc_dicts.get_item(n - 1)
    }

    /// `node in context.render_context`.
    pub fn rc_contains(&self, key: &Bound<'py, PyAny>) -> PyResult<bool> {
        self.rc_frame()?.contains(key)
    }

    /// `context.render_context[key]` (`KeyError` propagates).
    pub fn rc_get(&self, key: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        self.rc_frame()?.get_item(key)
    }

    /// `context.render_context[key] = value`.
    pub fn rc_set(&self, key: &Bound<'py, PyAny>, value: &Bound<'py, PyAny>) -> PyResult<()> {
        self.rc_frame()?.set_item(key, value)
    }

    /// `context.render_context.setdefault(key, default)` — on a miss writes
    /// `default` into the top frame and returns it; on a hit returns the
    /// stored value (mirrors `BaseContext.setdefault`).
    pub fn rc_setdefault(
        &self,
        key: &Bound<'py, PyAny>,
        default: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let frame = self.rc_frame()?;
        if let Ok(v) = frame.get_item(key) {
            return Ok(v);
        }
        frame.set_item(key, default)?;
        Ok(default.clone())
    }

    /// `key in context` (`BaseContext.__contains__`: top layer first).
    /// NOTE: `dicts.contains(key)` would compare the key against the layer
    /// *objects* (always False); must walk layers like the snapshot walk.
    pub fn context_has(&self, key: &str) -> PyResult<bool> {
        Ok(self
            .snapshot
            .for_each_rev(|d| Ok(d.contains(key)?.then_some(())))?
            .is_some())
    }

    /// Port of `BaseContext.set_upward`: set in the highest layer that
    /// already has `key`, else the top layer.
    pub fn set_upward(&self, key: &str, value: &Bound<'py, PyAny>) -> PyResult<()> {
        if self
            .snapshot
            .for_each_rev(|d| {
                if d.contains(key)? {
                    d.set_item(key, value)?;
                    return Ok(Some(()));
                }
                Ok(None)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.set_item(key, value)
    }

    /// `context.get(key)` (`None` default → `Ok(None)`): the snapshot walk
    /// when the context is exactly `Context`/`RequestContext` (neither
    /// overrides `get`), the real method otherwise.
    pub fn get(&self, key: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        self.get_key(&pyo3::types::PyString::new(self.py(), key))
    }

    /// `get` with a prebuilt (interned) key.
    pub fn get_key(
        &self,
        key: &Bound<'py, pyo3::types::PyString>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        if stock_get_type(self.py(), &self.ctx)? {
            return self.get_item_key(key);
        }
        let v = self.ctx.call_method1("get", (key,))?;
        Ok(if v.is_none() { None } else { Some(v) })
    }

    /// `context.new(values)` — fresh sibling context (same autoescape/tz).
    pub fn new_context(&self, values: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.new_context_dicts(values)?.0)
    }

    /// `new_context` plus the new context's `dicts` list when it was built
    /// natively (an exact `Context`/`RequestContext`, so `ctx[k] = v` is
    /// `dicts[-1][k] = v`).
    pub fn new_context_dicts(
        &self,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<(Bound<'py, PyAny>, Option<Bound<'py, PyList>>)> {
        if let Some((c, dicts)) = native_new(&self.ctx, values)? {
            return Ok((c, Some(dicts)));
        }
        Ok((self.ctx.call_method1("new", (values,))?, None))
    }

    #[must_use]
    pub fn dicts(&self) -> &Bound<'py, PyList> {
        &self.dicts
    }

    /// Temporarily swap `self.snapshot` to `[builtins, layer, optional_csrf]`
    /// for rendering a parse-proven `ctx_pure` template (reads only context
    /// keys/flags, never mutates layers or touches `render_context`).
    pub(crate) fn with_isolated_snapshot<F>(
        &mut self,
        layer: Bound<'py, PyAny>,
        csrf_layer: Option<Bound<'py, PyAny>>,
        f: F,
    ) -> PyResult<()>
    where
        F: FnOnce(&mut Self) -> PyResult<()>,
    {
        let py = self.py();
        let builtins = stock_builtins_dict(py)?.clone().into_any();
        let len = if csrf_layer.is_some() { 3 } else { 2 };
        let mut snap = SnapVec::Inline {
            buf: [Some(builtins), Some(layer), csrf_layer, None],
            len,
        };
        std::mem::swap(&mut self.snapshot, &mut snap);
        let res = f(self);
        self.snapshot = snap;
        res
    }
}

/// Read-only `{"True": True, "False": False, "None": None}` builtins dict
/// shared by `with_isolated_snapshot` (`ctx_pure` templates never mutate it).
fn stock_builtins_dict(py: Python<'_>) -> PyResult<&Bound<'_, PyDict>> {
    static B: PyOnceLock<Py<PyDict>> = PyOnceLock::new();
    Ok(B.get_or_try_init(py, || -> PyResult<Py<PyDict>> {
        let b = PyDict::new(py);
        b.set_item(pyo3::intern!(py, "True"), true)?;
        b.set_item(pyo3::intern!(py, "False"), false)?;
        b.set_item(pyo3::intern!(py, "None"), py.None())?;
        Ok(b.unbind())
    })?
    .bind(py))
}

fn opt_bool(obj: &Bound<'_, PyAny>, attr: &Bound<'_, pyo3::types::PyString>) -> PyResult<Option<bool>> {
    let v = obj.getattr(attr)?;
    if v.is_none() {
        Ok(None)
    } else {
        Ok(Some(v.is_truthy()?))
    }
}

/// True when `ctx` is exactly `django.template.context.Context` (not a
/// subclass: subclasses may override `push`/`pop` semantics).
fn exact_stock_context(py: Python<'_>, ctx: &Bound<'_, PyAny>) -> PyResult<bool> {
    static CONTEXT_TYPE: PyOnceLock<Py<pyo3::types::PyType>> = PyOnceLock::new();
    let ty = CONTEXT_TYPE.get_or_try_init(py, || -> PyResult<Py<pyo3::types::PyType>> {
        Ok(py
            .import("django.template.context")?
            .getattr("Context")?
            .cast_into::<pyo3::types::PyType>()?
            .unbind())
    })?;
    Ok(ctx.get_type().as_ptr() == ty.bind(py).as_ptr())
}

/// True when `ctx` is exactly `Context` or `RequestContext` (stock `get`).
fn stock_get_type(py: Python<'_>, ctx: &Bound<'_, PyAny>) -> PyResult<bool> {
    static TYPES: PyOnceLock<(usize, usize, Py<PyAny>)> = PyOnceLock::new();
    let t = TYPES.get_or_try_init(py, || -> PyResult<(usize, usize, Py<PyAny>)> {
        let m = py.import("django.template.context")?;
        let a = m.getattr("Context")?;
        let b = m.getattr("RequestContext")?;
        let keep = pyo3::types::PyTuple::new(py, [&a, &b])?.into_any().unbind();
        Ok((a.as_ptr() as usize, b.as_ptr() as usize, keep))
    })?;
    let p = ctx.get_type().as_ptr() as usize;
    Ok(p == t.0 || p == t.1)
}

struct NewTypes {
    context: Py<PyAny>,
    request_context: Py<PyAny>,
    render_context: Py<PyAny>,
    base_context: Py<PyAny>,
    object_new: Py<PyAny>,
    /// `{"True": True, "False": False, "None": None}`, copied per context.
    builtins: Py<PyDict>,
}

/// Native `Context.new(values)` for exact `Context`/`RequestContext`
/// (stock `copy(self)` + `_reset_dicts(values)`): `BaseContext.__copy__`
/// (shallow `__dict__` copy) plus `Context.__copy__`'s `render_context`
/// copy (itself a `BaseContext.__copy__`), then fresh `dicts`; the
/// `RequestContext.new` override drops `_processors_index`. `None` when
/// the shapes differ (caller runs the Python method).
fn native_new<'py>(
    ctx: &Bound<'py, PyAny>,
    values: &Bound<'py, PyAny>,
) -> PyResult<Option<(Bound<'py, PyAny>, Bound<'py, PyList>)>> {
    let py = ctx.py();
    static T: PyOnceLock<NewTypes> = PyOnceLock::new();
    let t = T.get_or_try_init(py, || -> PyResult<NewTypes> {
        let m = py.import("django.template.context")?;
        Ok(NewTypes {
            context: m.getattr("Context")?.unbind(),
            request_context: m.getattr("RequestContext")?.unbind(),
            render_context: m.getattr("RenderContext")?.unbind(),
            base_context: m.getattr("BaseContext")?.unbind(),
            object_new: py.eval(c"object.__new__", None, None)?.unbind(),
            builtins: {
                let b = PyDict::new(py);
                b.set_item("True", true)?;
                b.set_item("False", false)?;
                b.set_item("None", py.None())?;
                b.unbind()
            },
        })
    })?;
    let cls = ctx.get_type();
    let is_request = cls.is(t.request_context.bind(py));
    if !is_request && !cls.is(t.context.bind(py)) {
        return Ok(None);
    }
    let dunder = pyo3::intern!(py, "__dict__");
    let k_dicts = pyo3::intern!(py, "dicts");
    let Ok(d) = ctx.getattr(dunder)?.cast_into::<PyDict>() else {
        return Ok(None);
    };
    let Some(rc) = d.get_item(pyo3::intern!(py, "render_context"))? else {
        return Ok(None);
    };
    if !rc.get_type().is(t.render_context.bind(py)) {
        return Ok(None);
    }
    let Ok(rcd) = rc.getattr(dunder)?.cast_into::<PyDict>() else {
        return Ok(None);
    };
    let Some(rc_dicts) = rcd.get_item(k_dicts)? else {
        return Ok(None);
    };
    let Ok(rc_dicts) = rc_dicts.cast_into::<PyList>() else {
        return Ok(None);
    };
    let new_rcd = rcd.copy()?;
    new_rcd.set_item(k_dicts, rc_dicts.get_slice(0, rc_dicts.len()))?;
    let new_rc = t.object_new.bind(py).call1((rc.get_type(),))?;
    new_rc.setattr(dunder, new_rcd)?;
    let nd = d.copy()?;
    nd.set_item(pyo3::intern!(py, "render_context"), new_rc)?;
    let builtins = t.builtins.bind(py).copy()?;
    let dicts = PyList::new(py, [builtins])?;
    if values.is_instance(t.base_context.bind(py))? {
        let vd = values.getattr(k_dicts)?;
        let n = vd.len()?;
        for i in 1..n {
            dicts.append(vd.get_item(i)?)?;
        }
    } else if !values.is_none() {
        dicts.append(values)?;
    }
    nd.set_item(k_dicts, &dicts)?;
    if is_request {
        nd.del_item(pyo3::intern!(py, "_processors_index")).ok();
    }
    let new = t.object_new.bind(py).call1((cls,))?;
    new.setattr(dunder, nd)?;
    Ok(Some((new, dicts)))
}
