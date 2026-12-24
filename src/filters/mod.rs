//! Native implementations of Django's built-in filters.
//!
//! A native filter replaces the bridged Python call for the *stock* filters
//! in `django.template.defaultfilters` only. The overlay is installed at
//! registry-harvest time (`native_for`): an entry is native iff its name is
//! in `lookup` AND the registered function's `__module__` is
//! `django.template.defaultfilters` (a third-party filter shadowing a
//! built-in name keeps the Python path).
//!
//! - `stringfilter`-based natives receive the *stringified* input
//!   (`first = str(first)`) and return the body's result;
//! - stock marks the result in TWO layers: the generic outer layer
//!   (`getattr(func,"is_safe") and isinstance(raw_obj, SafeData)`) and the
//!   `stringfilter` inner layer (`isinstance(str(raw_obj), SafeData)` on the
//!   COERCED input). `apply_filter` reproduces both; `string_coerced` on the
//!   entry (from `__wrapped__`) selects the second layer;
//! - `needs_autoescape` filters receive `ae = Some(context.autoescape)`;
//!   the default `autoescape=True` kwarg is `unwrap_or(true)`.
//!
//! Natives that wrap Django utilities (escapejs, Truncator, dateformat, …)
//! call the *real* Python implementation, so branch deltas (e.g. 6.1's
//! `escapejs` C1 control range) apply automatically. `floatformat` and
//! `urlize` are full ports with per-branch detection and Python fallbacks
//! (see their modules; a mocked `Urlizer` disables the native path).

use std::cell::RefCell;
use std::collections::HashMap;

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::type_object::PyTypeInfo;
use pyo3::types::{PyDict, PyString};

use crate::render::context::Rctx;

pub(crate) mod dates;
mod floatformat;
mod html;
mod humanize;
mod lists;
mod misc;
mod numbers;
mod strings;
mod truncate_html;
mod urlize;

/// A native built-in filter.
///
/// `input` is the live value (BEFORE `stringfilter` str-coercion — each
/// native applies its own layer); `args` are the resolved positional
/// arguments after the input (literals arrive `mark_safe`'d exactly like on
/// the bridged path); `ae` is `Some(context.autoescape)` for
/// `needs_autoescape` filters. The return value is what the Python function
/// would have returned (body-internal `mark_safe` calls included).
pub type NativeFn = for<'py> fn(
    &mut Rctx<'py>,
    &Bound<'py, PyAny>,
    &[Bound<'py, PyAny>],
    Option<bool>,
) -> PyResult<Bound<'py, PyAny>>;

/// Optional terminal-filter fast path: when this filter is the final step of
/// a `{{ ... }}` `Node::Var`, it writes its rendered output directly into
/// `out` without allocating an intermediate Python `PyString` or `SafeString`.
///
/// `escape` is `true` when plain (non-`SafeData`) output must be HTML-escaped
/// (i.e. `autoescape && !inherited_safe`). Returns `Ok(true)` if rendered
/// directly into `out`, or `Ok(false)` to fall back to the normal `NativeFn`
/// path.
pub type NativeIntoFn = for<'py> fn(
    &mut Rctx<'py>,
    &Bound<'py, PyAny>,
    &[Bound<'py, PyAny>],
    Option<bool>,
    bool,
    &mut String,
) -> PyResult<bool>;

pub(crate) fn is_default_native(nf: Option<NativeFn>) -> bool {
    nf.is_some_and(|f| std::ptr::fn_addr_eq(f, misc::default as NativeFn))
}

fn lookup_into(name: &str) -> Option<NativeIntoFn> {
    match name {
        "floatformat" => Some(floatformat::floatformat_into),
        "date" => Some(dates::date_into),
        "time" => Some(dates::time_into),
        "join" => Some(lists::join_into),
        "urlize" => Some(urlize::urlize_into),
        "urlizetrunc" => Some(urlize::urlizetrunc_into),
        "filesizeformat" => Some(numbers::filesizeformat_into),
        "capfirst" => Some(strings::capfirst_into),
        "upper" => Some(strings::upper_into),
        "lower" => Some(strings::lower_into),
        "striptags" => Some(strings::striptags_into),
        "truncatechars" => Some(strings::truncatechars_into),
        "truncatewords" => Some(strings::truncatewords_into),
        "truncatechars_html" => Some(truncate_html::truncatechars_html_into),
        "truncatewords_html" => Some(truncate_html::truncatewords_html_into),
        _ => None,
    }
}

/// Terminal-render native overlay matching `native_for`.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn native_into_for(
    _py: Python<'_>,
    func: &Bound<'_, PyAny>,
    name: &str,
) -> PyResult<Option<NativeIntoFn>> {
    let Some(nf) = lookup_into(name) else {
        let module: String = func
            .getattr("__module__")
            .and_then(|m| m.extract())
            .unwrap_or_default();
        if module == "django.contrib.humanize.templatetags.humanize" {
            let qualname: String = func
                .getattr("__qualname__")
                .and_then(|m| m.extract())
                .unwrap_or_default();
            return Ok(match qualname.as_str() {
                "intcomma" => Some(humanize::intcomma_into),
                "intword" => Some(humanize::intword_into),
                _ => None,
            });
        }
        return Ok(None);
    };
    let module: String = func
        .getattr("__module__")
        .and_then(|m| m.extract())
        .unwrap_or_default();
    if module == "django.template.defaultfilters" {
        Ok(Some(nf))
    } else {
        Ok(None)
    }
}

/// Native implementation for a stock built-in name, `None` for filters that
/// stay bridged (`dictsort`, `dictsortreversed`) or unknown names.
pub(crate) fn lookup(name: &str) -> Option<NativeFn> {
    match name {
        // strings
        "addslashes" => Some(strings::addslashes),
        "capfirst" => Some(strings::capfirst),
        "center" => Some(strings::center),
        "cut" => Some(strings::cut),
        "stringformat" => Some(strings::stringformat),
        "striptags" => Some(strings::striptags),
        "slugify" => Some(strings::slugify),
        "title" => Some(strings::title),
        "truncatechars" => Some(strings::truncatechars),
        "truncatewords" => Some(strings::truncatewords),
        "truncatechars_html" => Some(truncate_html::truncatechars_html),
        "truncatewords_html" => Some(truncate_html::truncatewords_html),
        "upper" => Some(strings::upper),
        "lower" => Some(strings::lower),
        "wordcount" => Some(strings::wordcount),
        "wordwrap" => Some(strings::wordwrap),
        "ljust" => Some(strings::ljust),
        "rjust" => Some(strings::rjust),
        // lists
        "first" => Some(lists::first),
        "join" => Some(lists::join),
        "last" => Some(lists::last),
        "length" => Some(lists::length),
        "make_list" => Some(lists::make_list),
        "random" => Some(lists::random),
        "slice" => Some(lists::slice_filter),
        "unordered_list" => Some(html::unordered_list),
        // numbers
        "add" => Some(numbers::add),
        "get_digit" => Some(numbers::get_digit),
        "divisibleby" => Some(numbers::divisibleby),
        "pluralize" => Some(numbers::pluralize),
        "floatformat" => Some(floatformat::floatformat),
        "filesizeformat" => Some(numbers::filesizeformat),
        // html strings
        "escape" => Some(html::escape_filter),
        "escapeseq" => Some(html::escapeseq),
        "force_escape" => Some(html::force_escape),
        "escapejs" => Some(html::escapejs_filter),
        "json_script" => Some(html::json_script),
        "linebreaks" => Some(html::linebreaks_filter),
        "linebreaksbr" => Some(html::linebreaksbr),
        "linenumbers" => Some(html::linenumbers),
        "safe" => Some(html::safe),
        "safeseq" => Some(html::safeseq),
        "urlize" => Some(urlize::urlize),
        "urlizetrunc" => Some(urlize::urlizetrunc),
        "urlencode" => Some(html::urlencode),
        "iriencode" => Some(html::iriencode),
        // dates
        "date" => Some(dates::date),
        "time" => Some(dates::time),
        "timesince" => Some(dates::timesince_filter),
        "timeuntil" => Some(dates::timeuntil_filter),
        // logic / misc
        "default" => Some(misc::default),
        "default_if_none" => Some(misc::default_if_none),
        "yesno" => Some(misc::yesno),
        "phone2numeric" => Some(misc::phone2numeric),
        "pprint" => Some(misc::pprint),
        _ => None,
    }
}

/// The native overlay: a name in `lookup` maps to Rust ONLY when the
/// registered function really comes from `django.template.defaultfilters`.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn native_for(
    _py: Python<'_>,
    func: &Bound<'_, PyAny>,
    name: &str,
) -> PyResult<Option<NativeFn>> {
    let Some(nf) = lookup(name) else {
        return Ok(humanize_native(func));
    };
    let module: String = func
        .getattr("__module__")
        .and_then(|m| m.extract())
        .unwrap_or_default();
    if module == "django.template.defaultfilters" {
        Ok(Some(nf))
    } else {
        Ok(None)
    }
}

/// Natives for stock `django.contrib.humanize` filters, matched by module
/// and function name.
fn humanize_native(func: &Bound<'_, PyAny>) -> Option<NativeFn> {
    let module: String = func.getattr("__module__").and_then(|m| m.extract()).ok()?;
    if module != "django.contrib.humanize.templatetags.humanize" {
        return None;
    }
    let qualname: String = func.getattr("__qualname__").and_then(|m| m.extract()).ok()?;
    match qualname.as_str() {
        "intcomma" => Some(humanize::intcomma),
        "intword" => Some(humanize::intword),
        "naturaltime" => Some(humanize::naturaltime),
        "ordinal" => Some(humanize::ordinal),
        _ => None,
    }
}

/// `tmpl % arg` for a translated template whose only `%` starts `key`
/// (`"%(size)d"`, `"%s"`, ...), with `value` already formatted the way
/// that conversion would; `None` for any other template shape (the caller
/// then runs the Python filter, which formats or raises like stock).
pub(crate) fn substitute(tmpl: &Bound<'_, PyAny>, key: &str, value: &str) -> Option<String> {
    let t = tmpl.cast_exact::<PyString>().ok()?.to_str().ok()?;
    let pos = t.find(key)?;
    (t.matches('%').count() == 1).then(|| format!("{}{value}{}", &t[..pos], &t[pos + key.len()..]))
}

/// `True` iff `e` is an instance of exception type `T` (Python class check).
pub(crate) fn is_err<T: PyTypeInfo>(py: Python<'_>, e: &PyErr) -> bool {
    e.is_instance_of::<T>(py)
}

/// Snapshot of the live translation settings that can change the output of
/// lazily-translated filter text (Django resolves those per call, so caches
/// must key on the current values). `None` on any lookup failure — callers
/// then fall back to the Python path (which raises the same errors stock
/// would).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TransState {
    pub lang: String,
    /// Bit 0: `gettext` resolved to `trans_real`; bit 1: `pgettext` did.
    /// `_trans` resolves each function independently (on first use, by the
    /// `USE_I18N` of that moment), so they can disagree after
    /// `override_settings(USE_I18N=...)`; month/weekday tables mix both.
    pub real: u8,
}

/// Live `(language, USE_I18N)` snapshot.
///
/// The language is read through `trans_real._active`'s backing contextvar
/// (~0.1 µs `.get`) instead of `get_language()` (~7 µs through the asgiref
/// `Local.__getattr__` chain). Stock semantics: `_active.value.to_language()`
/// when this thread set `_active`, else `settings.LANGUAGE_CODE` (which also
/// covers `trans_null`, which ignores `_active` entirely; see `trans_impl`).
/// Any unexpected shape → `None`; callers then fall back to the Python path.
pub(crate) fn trans_state(py: Python<'_>) -> Option<TransState> {
    let mut real = 0u8;
    for (bit, name) in [(1u8, "gettext"), (2u8, "pgettext")] {
        if let TransImpl::Real = trans_impl(py, name)? {
            real |= bit;
        }
    }
    if real == 0 {
        return Some(TransState {
            lang: String::new(),
            real,
        });
    }
    // The catalog `trans_real.gettext` uses: the active translation, else
    // `_default` (`settings.LANGUAGE_CODE`) — not `get_language()`, which
    // `_trans` may route to `trans_null` independently.
    let lang = match cvar_language(py) {
        CvarLang::Lang(LangVal::PyStr(s)) => s.to_str().ok()?.to_string(),
        // `deactivate_all()`: a `NullTranslations` (untranslated text).
        CvarLang::Lang(LangVal::None) => "\0deactivated".to_string(),
        CvarLang::Unset => setting(py, "LANGUAGE_CODE")?.extract().ok()?,
        CvarLang::Unknown => return None,
    };
    Some(TransState { lang, real })
}

/// Zero-allocation variant of `trans_state` for hot render paths (`dates.rs`).
pub(crate) fn trans_state_fast<'py>(py: Python<'py>) -> Option<(u8, LangVal<'py>)> {
    let mut real = 0u8;
    for (bit, name) in [(1u8, "gettext"), (2u8, "pgettext")] {
        if let TransImpl::Real = trans_impl(py, name)? {
            real |= bit;
        }
    }
    if real == 0 {
        return Some((0, LangVal::None));
    }
    let lang = match cvar_language(py) {
        CvarLang::Lang(l) => l,
        CvarLang::Unset => {
            let v = setting(py, "LANGUAGE_CODE")?;
            if v.is_none() {
                LangVal::None
            } else {
                LangVal::PyStr(v.cast_into_exact::<PyString>().ok()?)
            }
        }
        CvarLang::Unknown => return None,
    };
    Some((real, lang))
}

/// Return an interned `PyString` for hot static names without allocating.
#[inline]
fn intern_key<'py>(py: Python<'py>, name: &str) -> Option<&'py Bound<'py, PyString>> {
    Some(match name {
        "get_language" => pyo3::intern!(py, "get_language"),
        "gettext" => pyo3::intern!(py, "gettext"),
        "pgettext" => pyo3::intern!(py, "pgettext"),
        "ngettext" => pyo3::intern!(py, "ngettext"),
        "npgettext" => pyo3::intern!(py, "npgettext"),
        "LANGUAGE_CODE" => pyo3::intern!(py, "LANGUAGE_CODE"),
        "USE_I18N" => pyo3::intern!(py, "USE_I18N"),
        "USE_TZ" => pyo3::intern!(py, "USE_TZ"),
        "TIME_ZONE" => pyo3::intern!(py, "TIME_ZONE"),
        "USE_THOUSAND_SEPARATOR" => pyo3::intern!(py, "USE_THOUSAND_SEPARATOR"),
        "URLIZE_ASSUME_HTTPS" => pyo3::intern!(py, "URLIZE_ASSUME_HTTPS"),
        _ => return None,
    })
}

/// Live `settings.<name>`.
///
/// Django caches every setting value it reads in `LazySettings.__dict__`
/// and pops those entries on `override_settings` / direct assignment, so
/// reading the instance `__dict__` directly sees every change while
/// skipping the proxy `__getattr__` (~0.4 us/lookup). Cold entries fall
/// back to plain getattr, which re-populates the cache.
pub(crate) fn setting<'py>(py: Python<'py>, name: &str) -> Option<Bound<'py, PyAny>> {
    static SETTINGS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    static DICT: PyOnceLock<Py<pyo3::types::PyDict>> = PyOnceLock::new();
    let settings = SETTINGS
        .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
            Ok(py.import("django.conf")?.getattr("settings")?.unbind())
        })
        .ok()?
        .bind(py);
    // The LazySettings instance `__dict__` is one live dict object mutated
    // in place (values cached on read, popped on override) — its identity
    // is stable, so only the contents are re-read per call.
    let cache = DICT
        .get_or_try_init(py, || -> PyResult<Py<pyo3::types::PyDict>> {
            settings
                .getattr("__dict__")?
                .cast_into::<pyo3::types::PyDict>()
                .map(Bound::unbind)
                .map_err(Into::into)
        })
        .ok()?
        .bind(py);
    if let Some(k) = intern_key(py, name) {
        return match cache.get_item(k).ok().flatten() {
            Some(v) => Some(v),
            None => settings.getattr(k).ok(),
        };
    }
    match cache.get_item(name).ok().flatten() {
        Some(v) => Some(v),
        None => settings.getattr(name).ok(),
    }
}

/// Which module `django.utils.translation._trans.<name>` dispatches to.
enum TransImpl {
    Real,
    Null,
}

/// `Trans.__getattr__` resolves each function once (by `settings.USE_I18N`
/// at that moment) and caches it on `_trans`; Django never clears that cache
/// when `USE_I18N` changes later. Follow the cached choice, and use the
/// setting only for a not-yet-resolved name. `None` for anything else (a
/// patched function): callers take the Python path.
fn trans_impl(py: Python<'_>, name: &str) -> Option<TransImpl> {
    static MODS: PyOnceLock<(Py<PyDict>, Py<PyDict>, Py<PyDict>)> = PyOnceLock::new();
    let (trans, real, null) = MODS
        .get_or_try_init(py, || -> PyResult<_> {
            let tr = py.import("django.utils.translation")?;
            Ok((
                tr.getattr("_trans")?.getattr("__dict__")?.cast_into::<PyDict>()?.unbind(),
                py.import("django.utils.translation.trans_real")?.dict().unbind(),
                py.import("django.utils.translation.trans_null")?.dict().unbind(),
            ))
        })
        .ok()?;
    let resolved = if let Some(k) = intern_key(py, name) {
        trans.bind(py).get_item(k).ok()?
    } else {
        trans.bind(py).get_item(name).ok()?
    };
    let Some(resolved) = resolved else {
        return Some(if setting(py, "USE_I18N")?.is_truthy().ok()? {
            TransImpl::Real
        } else {
            TransImpl::Null
        });
    };
    let is = |d: &Py<PyDict>| {
        let hit = if let Some(k) = intern_key(py, name) {
            d.bind(py).get_item(k).ok().flatten()
        } else {
            d.bind(py).get_item(name).ok().flatten()
        };
        hit.is_some_and(|f| f.is(&resolved))
    };
    if is(real) {
        Some(TransImpl::Real)
    } else if is(null) {
        Some(TransImpl::Null)
    } else {
        None
    }
}

/// Zero-allocation language value borrowed from a Python `str` (or `None`
/// after `deactivate_all()`).
pub(crate) enum LangVal<'py> {
    None,
    PyStr(Bound<'py, PyString>),
}

impl<'py> LangVal<'py> {
    #[inline]
    pub(crate) fn as_deref(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::PyStr(s) => s.to_str().ok(),
        }
    }
}

/// Native `django.utils.translation.get_language()`: `Some(lang)` with
/// `LangVal::None` after `deactivate_all()` (whose `to_language` returns
/// None); outer `None` when the answer cannot be derived natively (callers
/// take the Python path).
pub(crate) fn get_language<'py>(py: Python<'py>) -> Option<LangVal<'py>> {
    let from_setting = || -> Option<LangVal<'py>> {
        let v = setting(py, "LANGUAGE_CODE")?;
        if v.is_none() {
            Some(LangVal::None)
        } else {
            Some(LangVal::PyStr(v.cast_into_exact::<PyString>().ok()?))
        }
    };
    if let TransImpl::Null = trans_impl(py, "get_language")? {
        // `trans_null.get_language` → `settings.LANGUAGE_CODE`.
        return from_setting();
    }
    match cvar_language(py) {
        CvarLang::Lang(l) => Some(l),
        CvarLang::Unset => from_setting(),
        CvarLang::Unknown => None,
    }
}

/// Outcome of reading `trans_real._active` natively.
enum CvarLang<'py> {
    /// No translation active for this thread (stock falls back to
    /// `settings.LANGUAGE_CODE`).
    Unset,
    /// `_active.value.to_language()` (`LangVal::None` after `deactivate_all()`).
    Lang(LangVal<'py>),
    /// Unexpected shape / failed call.
    Unknown,
}

/// Language from `trans_real._active`'s contextvar: the stored `_Storage`
/// must be tagged to the current thread (`_CVar._storage()` semantics —
/// storage merely inherited from another thread stays invisible, exactly
/// like stock). Memoizes `active.to_language()` for stock `DjangoTranslation`
/// / `NullTranslations` instances (whose language never changes after init).
fn cvar_language<'py>(py: Python<'py>) -> CvarLang<'py> {
    static TRANS_TYPES: PyOnceLock<(Py<pyo3::types::PyType>, Py<pyo3::types::PyType>)> =
        PyOnceLock::new();
    type LangMemo = Option<(Py<PyAny>, Option<Py<PyString>>)>;
    thread_local! {
        static LAST_LANG: RefCell<LangMemo> = const { RefCell::new(None) };
    }
    let inner = || -> Option<CvarLang<'py>> {
        let cvar = TRANS_ACTIVE.cvar(py)?;
        let Some(active) = local_value(py, &cvar)? else {
            return Some(CvarLang::Unset);
        };
        if active.is_none() {
            return Some(CvarLang::Unset);
        }
        if let Some(hit) = LAST_LANG.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|(obj, _)| obj.bind(py).is(&active))
                .map(|(_, lang)| match lang {
                    Some(s) => LangVal::PyStr(s.bind(py).clone()),
                    None => LangVal::None,
                })
        }) {
            return Some(CvarLang::Lang(hit));
        }
        let l = active.call_method0(pyo3::intern!(py, "to_language")).ok()?;
        let lang = if l.is_none() {
            LangVal::None
        } else {
            LangVal::PyStr(l.cast_into_exact::<PyString>().ok()?)
        };
        if let Ok((dt, nt)) = TRANS_TYPES.get_or_try_init(py, || -> PyResult<_> {
            let dt = py
                .import("django.utils.translation.trans_real")?
                .getattr("DjangoTranslation")?
                .cast_into::<pyo3::types::PyType>()?
                .unbind();
            let nt = py
                .import("gettext")?
                .getattr("NullTranslations")?
                .cast_into::<pyo3::types::PyType>()?
                .unbind();
            Ok((dt, nt))
        }) {
            let ty = active.get_type();
            if ty.is(dt.bind(py)) || ty.is(nt.bind(py)) {
                let stored = match &lang {
                    LangVal::PyStr(s) => Some(s.clone().unbind()),
                    LangVal::None => None,
                };
                LAST_LANG.with(|c| {
                    *c.borrow_mut() = Some((active.clone().unbind(), stored));
                });
            }
        }
        Some(CvarLang::Lang(lang))
    };
    inner().unwrap_or(CvarLang::Unknown)
}

/// `active_translation.gettext(eol)` — the body of `trans_real.gettext`
/// minus the asgiref `Local` chain: once `_trans` has resolved `gettext` to
/// `trans_real.gettext`, the active translation is read from
/// `trans_real._active`'s contextvar (else the module's `_default`) and its
/// own `.gettext` is called. For stock `DjangoTranslation` / `NullTranslations`
/// instances (whose catalog is immutable after construction), results are
/// memoized per translation object in a bounded thread-local map.
fn fast_gettext<'py>(py: Python<'py>, eol: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    static MODS: PyOnceLock<(
        Py<PyDict>,
        Py<PyDict>,
        Py<PyAny>,
        Py<pyo3::types::PyType>,
        Py<pyo3::types::PyType>,
    )> = PyOnceLock::new();
    type GtMemo = Option<(Py<PyAny>, HashMap<String, Py<PyAny>>)>;
    thread_local! {
        static GT_MEMO: RefCell<GtMemo> = const { RefCell::new(None) };
    }
    if eol.is_empty() {
        return Ok(None);
    }
    let (trans_dict, real_dict, real_gettext, dt_ty, nt_ty) =
        MODS.get_or_try_init(py, || -> PyResult<_> {
            let tr = py.import("django.utils.translation")?;
            let real = py.import("django.utils.translation.trans_real")?;
            let dt = real
                .getattr("DjangoTranslation")?
                .cast_into::<pyo3::types::PyType>()?
                .unbind();
            let nt = py
                .import("gettext")?
                .getattr("NullTranslations")?
                .cast_into::<pyo3::types::PyType>()?
                .unbind();
            Ok((
                tr.getattr("_trans")?.getattr("__dict__")?.cast_into::<PyDict>()?.unbind(),
                real.dict().unbind(),
                real.getattr("gettext")?.unbind(),
                dt,
                nt,
            ))
        })?;
    // `Trans.__getattr__` caches the resolved function on first use;
    // anything else there (trans_null, a patch) → Python path.
    let Some(resolved) = trans_dict
        .bind(py)
        .get_item(pyo3::intern!(py, "gettext"))?
    else {
        return Ok(None);
    };
    if !resolved.is(real_gettext.bind(py)) {
        return Ok(None);
    }
    let Some(cvar) = TRANS_ACTIVE.cvar(py) else {
        return Ok(None);
    };
    let Some(active) = local_value(py, &cvar) else {
        return Ok(None);
    };
    let obj = match active {
        Some(a) => a,
        None => match real_dict.bind(py).get_item(pyo3::intern!(py, "_default"))? {
            Some(d) if !d.is_none() => d,
            _ => return Ok(None),
        },
    };
    let ty = obj.get_type();
    let cacheable = ty.is(dt_ty.bind(py)) || ty.is(nt_ty.bind(py));
    if cacheable {
        let hit = GT_MEMO.with(|m| match &*m.borrow() {
            Some((prev, map)) if prev.bind(py).is(&obj) => map.get(eol).map(|v| v.clone_ref(py)),
            _ => None,
        });
        if let Some(v) = hit {
            return Ok(Some(v.into_bound(py)));
        }
    }
    let res = obj.call_method1(pyo3::intern!(py, "gettext"), (eol,))?;
    if cacheable {
        GT_MEMO.with(|m| {
            let mut m = m.borrow_mut();
            match &mut *m {
                Some((prev, map)) if prev.bind(py).is(&obj) && map.len() < 4096 => {
                    map.insert(eol.to_string(), res.clone().unbind());
                }
                _ => {
                    let mut map = HashMap::new();
                    map.insert(eol.to_string(), res.clone().unbind());
                    *m = Some((obj.clone().unbind(), map));
                }
            }
        });
    }
    Ok(Some(res))
}

/// Which translation `django.utils.translation.<fname>` would consult.
enum TransObj<'py> {
    /// `_trans.<fname>` is `trans_real.<fname>`: the active translation
    /// object (else `_default`).
    Real(Bound<'py, PyAny>),
    /// `_trans.<fname>` is `trans_null.<fname>` (no translation at all).
    Null,
}

/// The public `django.utils.translation` module functions (Python path).
fn translation_fn<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    static MOD: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    MOD.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        Ok(py.import("django.utils.translation")?.into_any().unbind())
    })?
    .bind(py)
    .getattr(name)
}

/// `CONTEXT_SEPARATOR in result` for a translation result.
fn has_ctx_sep(r: &Bound<'_, PyAny>) -> PyResult<bool> {
    r.contains("\x04")
}

/// Native `django.utils.translation.gettext` / `pgettext` / `ngettext` /
/// `npgettext` for plain `str` messages: once `_trans` has resolved the
/// function to `trans_real`, the active translation object's own method is
/// called directly (skipping the module functions and the asgiref `Local`
/// chain); `trans_null` is answered natively; anything else (unresolved,
/// patched, unreadable state) calls the real module function. The active
/// translation is read once per `Translator`, so callers making several
/// lookups for one value share it.
#[allow(clippy::option_option)] // not read / unreadable / set, like `local_value`
pub(crate) struct Translator<'py> {
    py: Python<'py>,
    /// `_active.value` read from its contextvar: outer `None` = not read
    /// yet, `Some(None)` = unreadable.
    active: std::cell::OnceCell<Option<Option<Bound<'py, PyAny>>>>,
}

impl<'py> Translator<'py> {
    pub(crate) fn new(py: Python<'py>) -> Self {
        Self {
            py,
            active: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn py(&self) -> Python<'py> {
        self.py
    }

    /// The translation `trans_real.<fname>` would use: `_active.value` when
    /// set, else `_default`. An `_active.value` explicitly set to `None` is
    /// skipped by `do_ntranslate` (`ntranslate`) but crashes `gettext`, so
    /// the latter takes the Python path. `None` also for a patched `_trans`,
    /// an unreadable `_active` or an unset `_default` (the Python function
    /// then initializes it).
    fn obj(&self, fname: &str, ntranslate: bool) -> PyResult<Option<TransObj<'py>>> {
        static REAL: PyOnceLock<Py<PyDict>> = PyOnceLock::new();
        let py = self.py;
        match trans_impl(py, fname) {
            None => return Ok(None),
            Some(TransImpl::Null) => return Ok(Some(TransObj::Null)),
            Some(TransImpl::Real) => {}
        }
        let active = self.active.get_or_init(|| {
            let cvar = TRANS_ACTIVE.cvar(py)?;
            local_value(py, &cvar)
        });
        let Some(active) = active else {
            return Ok(None);
        };
        match active {
            Some(a) if !a.is_none() => return Ok(Some(TransObj::Real(a.clone()))),
            Some(_) if !ntranslate => return Ok(None),
            _ => {}
        }
        let real = REAL
            .get_or_try_init(py, || -> PyResult<Py<PyDict>> {
                Ok(py.import("django.utils.translation.trans_real")?.dict().unbind())
            })?
            .bind(py);
        Ok(match real.get_item("_default")? {
            Some(d) if !d.is_none() => Some(TransObj::Real(d)),
            _ => None,
        })
    }

    /// `gettext(message)`.
    pub(crate) fn gettext(&self, message: &str) -> PyResult<Bound<'py, PyAny>> {
        let py = self.py;
        let eol = eol_normalize(message);
        if !eol.is_empty() {
            match self.obj("gettext", false)? {
                Some(TransObj::Real(t)) => {
                    return t.call_method1(pyo3::intern!(py, "gettext"), (eol.as_ref(),));
                }
                Some(TransObj::Null) => return Ok(PyString::new(py, message).into_any()),
                None => {}
            }
        }
        translation_fn(py, "gettext")?.call1((message,))
    }

    /// `pgettext(context, message)`.
    pub(crate) fn pgettext(&self, context: &str, message: &str) -> PyResult<Bound<'py, PyAny>> {
        let py = self.py;
        match self.obj("pgettext", false)? {
            Some(TransObj::Null) => Ok(PyString::new(py, message).into_any()),
            // `trans_real.pgettext` → its module-global `gettext` (never an
            // empty message: it holds the separator).
            Some(TransObj::Real(t)) => {
                let ctxt = format!("{context}\x04{message}");
                let r = t.call_method1(
                    pyo3::intern!(py, "gettext"),
                    (eol_normalize(&ctxt).as_ref(),),
                )?;
                if has_ctx_sep(&r)? {
                    return Ok(PyString::new(py, message).into_any());
                }
                Ok(r)
            }
            None => translation_fn(py, "pgettext")?.call1((context, message)),
        }
    }

    /// `ngettext(singular, plural, number)`.
    pub(crate) fn ngettext(
        &self,
        singular: &str,
        plural: &str,
        number: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = self.py;
        match self.obj("ngettext", true)? {
            Some(TransObj::Real(t)) => {
                t.call_method1(pyo3::intern!(py, "ngettext"), (singular, plural, number))
            }
            Some(TransObj::Null) => Ok(PyString::new(
                py,
                if number.eq(1)? { singular } else { plural },
            )
            .into_any()),
            None => translation_fn(py, "ngettext")?.call1((singular, plural, number)),
        }
    }

    /// `ngettext(singular, plural, n)` / `gettext(singular)` (`n = None`)
    /// for static msgids, memoized per translation object: a
    /// `DjangoTranslation`'s catalog never changes after construction, and
    /// a reload builds new objects, so results are keyed on the object
    /// itself (held, so its identity can't be reused). `trans_null` and the
    /// Python fallback paths are not memoized.
    pub(crate) fn cached(
        &self,
        singular: &'static str,
        plural: &'static str,
        n: Option<i64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        type Memo = Option<(Py<PyAny>, HashMap<(&'static str, Option<i64>), Py<PyAny>>)>;
        thread_local! {
            static MEMO: RefCell<Memo> = const { RefCell::new(None) };
        }
        let py = self.py;
        let fname = if n.is_some() { "ngettext" } else { "gettext" };
        let compute = || match n {
            Some(n) => self.ngettext(singular, plural, &n.into_pyobject(py)?.into_any()),
            None => self.gettext(singular),
        };
        let Some(TransObj::Real(t)) = self.obj(fname, n.is_some())? else {
            return compute();
        };
        let key = (singular, n);
        let hit = MEMO.with(|m| match &*m.borrow() {
            Some((obj, map)) if obj.bind(py).is(&t) => map.get(&key).map(|v| v.clone_ref(py)),
            _ => None,
        });
        if let Some(v) = hit {
            return Ok(v.into_bound(py));
        }
        let v = compute()?;
        MEMO.with(|m| {
            let mut m = m.borrow_mut();
            match &mut *m {
                Some((obj, map)) if obj.bind(py).is(&t) && map.len() < 4096 => {
                    map.insert(key, v.clone().unbind());
                }
                _ => {
                    let mut map = HashMap::new();
                    map.insert(key, v.clone().unbind());
                    *m = Some((t.clone().unbind(), map));
                }
            }
        });
        Ok(v)
    }

    /// `npgettext(context, singular, plural, number)`.
    pub(crate) fn npgettext(
        &self,
        context: &str,
        singular: &str,
        plural: &str,
        number: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = self.py;
        match self.obj("npgettext", true)? {
            // `trans_real.npgettext` → its module-global `ngettext`
            // (`do_ntranslate`): the contextual pair, then the bare one when
            // the result still holds the separator (untranslated).
            Some(TransObj::Real(t)) => {
                let name = pyo3::intern!(py, "ngettext");
                let r = t.call_method1(
                    name,
                    (
                        format!("{context}\x04{singular}"),
                        format!("{context}\x04{plural}"),
                        number,
                    ),
                )?;
                if has_ctx_sep(&r)? {
                    return t.call_method1(name, (singular, plural, number));
                }
                Ok(r)
            }
            Some(TransObj::Null) => Ok(PyString::new(
                py,
                if number.eq(1)? { singular } else { plural },
            )
            .into_any()),
            None => translation_fn(py, "npgettext")?.call1((context, singular, plural, number)),
        }
    }
}

fn eol_normalize(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\r') {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// `str(django.utils.translation.gettext(mark_safe(msgid)))`.
pub(crate) fn gettext_safe<'py>(py: Python<'py>, msgid: &str) -> PyResult<Bound<'py, PyString>> {
    if let Some(r) = fast_gettext(py, &eol_normalize(msgid))? {
        return r.str();
    }
    let safe = crate::render::value::mark_safe_bound(&PyString::new(py, msgid).into_any())?;
    utils(py)?.gettext.bind(py).call1((safe,))?.str()
}

/// `str(value)` for a `gettext_lazy(message)` proxy, through the fast
/// gettext path: the proxy's `__str__` is `str(gettext(*_args, **_kw))`,
/// and `trans_real.gettext` returns `mark_safe(result)` for a `SafeData`
/// message. `Ok(None)` for anything else (other lazy types, extra args,
/// message types other than exact `str`/`SafeString`, or no fast path) —
/// the caller then runs plain `str(value)`.
pub(crate) fn lazy_gettext_str<'py>(
    value: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyString>>> {
    static PROXY: PyOnceLock<Option<Py<pyo3::types::PyType>>> = PyOnceLock::new();
    let py = value.py();
    let Some(proxy) = PROXY.get_or_init(py, || {
        py.import("django.utils.translation")
            .and_then(|m| m.getattr("gettext_lazy")?.call1(("",)))
            .map(|p| p.get_type().unbind())
            .ok()
    }) else {
        return Ok(None);
    };
    if !std::ptr::eq(crate::render::value::type_ptr(value), proxy.as_ptr().cast()) {
        return Ok(None);
    }
    let Ok(args) = value.getattr(pyo3::intern!(py, "_args")) else {
        return Ok(None);
    };
    let Ok(args) = args.cast_into::<pyo3::types::PyTuple>() else {
        return Ok(None);
    };
    if args.len() != 1 {
        return Ok(None);
    }
    match value.getattr(pyo3::intern!(py, "_kw")) {
        Ok(kw) => match kw.cast::<PyDict>() {
            Ok(d) if d.is_empty() => {}
            _ => return Ok(None),
        },
        Err(_) => return Ok(None),
    }
    let msg = args.get_item(0)?;
    let h = crate::render::value::helpers(py)?;
    let safe = std::ptr::eq(
        crate::render::value::type_ptr(&msg),
        h.safe_string.as_ptr().cast(),
    );
    if !safe && !msg.is_exact_instance_of::<PyString>() {
        return Ok(None);
    }
    let Ok(text) = msg.cast::<PyString>()?.to_str() else {
        return Ok(None);
    };
    let Some(r) = fast_gettext(py, &eol_normalize(text))? else {
        return Ok(None);
    };
    if safe {
        return crate::render::value::mark_safe_bound(&r)?.str().map(Some);
    }
    r.str().map(Some)
}

// CPython public C APIs for contextvars and thread identity.
extern "C" {
    fn PyContextVar_Get(
        var: *mut pyo3::ffi::PyObject,
        default_value: *mut pyo3::ffi::PyObject,
        value: *mut *mut pyo3::ffi::PyObject,
    ) -> std::ffi::c_int;
    fn PyThread_get_thread_ident() -> std::ffi::c_ulong;
}

/// `getattr(local, "value")` for an asgiref `Local` given its backing
/// contextvar (see `LocalSlot`): `Some(None)` when unset for this thread,
/// `Some(Some(v))` when set, outer `None` on an unexpected shape. The stored
/// `_Storage` must be tagged to the current thread (`_CVar._storage()`
/// semantics — storage merely inherited from another thread stays
/// invisible, exactly like stock).
#[allow(clippy::option_option)] // unset vs set vs unreadable, like `get_language`
pub(crate) fn local_value<'py>(
    py: Python<'py>,
    cvar: &Bound<'py, PyAny>,
) -> Option<Option<Bound<'py, PyAny>>> {
    let mut out: *mut pyo3::ffi::PyObject = std::ptr::null_mut();
    // SAFETY: `cvar` is a live Python object and GIL is held.
    let rc = unsafe { PyContextVar_Get(cvar.as_ptr(), std::ptr::null_mut(), &raw mut out) };
    if rc != 0 {
        let _ = PyErr::fetch(py);
        return None;
    }
    if out.is_null() {
        return Some(None);
    }
    // SAFETY: `PyContextVar_Get` returns a new strong reference when non-null.
    let storage = unsafe { Bound::from_owned_ptr(py, out) };
    if storage.is_none() {
        return Some(None);
    }
    let ident = u64::try_from(unsafe { PyThread_get_thread_ident() }).ok()?;
    let tid: u64 = storage
        .getattr(pyo3::intern!(py, "thread_id"))
        .ok()?
        .extract()
        .ok()?;
    if tid != ident {
        return Some(None);
    }
    storage
        .getattr(pyo3::intern!(py, "data"))
        .ok()?
        .cast_into::<PyDict>()
        .ok()?
        .get_item(pyo3::intern!(py, "value"))
        .ok()
}

/// `django.templatetags.tz.datetimeobject`: the bare `datetime` subclass
/// the `localtime`/`utc`/`timezone` filters return (its only addition is
/// the `convert_to_local_time` instance attribute). Looked up in
/// `sys.modules` rather than imported (no instance can exist before the
/// module loads) and cached once found, only if the class body is empty
/// at that point (a class patched by then keeps the Python path).
fn tz_datetimeobject(py: Python<'_>) -> Option<&Bound<'_, pyo3::types::PyType>> {
    static TY: PyOnceLock<Py<pyo3::types::PyType>> = PyOnceLock::new();
    if let Some(t) = TY.get(py) {
        return Some(t.bind(py));
    }
    let modules = py.import("sys").ok()?.getattr("modules").ok()?;
    let tz = modules.get_item("django.templatetags.tz").ok()?;
    let ty = tz.getattr("datetimeobject").ok()?.cast_into::<pyo3::types::PyType>().ok()?;
    let plain = ty.getattr("__dict__").ok()?.try_iter().ok()?.all(|k| {
        k.ok().and_then(|k| k.extract::<String>().ok()).is_some_and(|k| {
            matches!(
                k.as_str(),
                "__module__"
                    | "__qualname__"
                    | "__doc__"
                    | "__dict__"
                    | "__weakref__"
                    | "__firstlineno__"
                    | "__static_attributes__"
            )
        })
    });
    if !plain || ty.getattr("__bases__").ok()?.len().ok()? != 1 {
        return None;
    }
    let _ = TY.set(py, ty.unbind());
    TY.get(py).map(|t| t.bind(py))
}

/// `True` for an exact `datetime.datetime` or a stock `tz.datetimeobject`
/// — the types the native datetime paths treat alike (same C layout, no
/// overridden methods).
pub(crate) fn is_stock_datetime(value: &Bound<'_, PyAny>) -> bool {
    use pyo3::types::PyDateTime;
    let py = value.py();
    let tp = crate::render::value::type_ptr(value);
    if std::ptr::eq(tp, py.get_type::<PyDateTime>().as_ptr().cast()) {
        return true;
    }
    value.is_instance_of::<PyDateTime>()
        && tz_datetimeobject(py).is_some_and(|t| std::ptr::eq(tp, t.as_ptr().cast()))
}

/// Native `django.utils.timezone.template_localtime(value, use_tz)` for an
/// exact `datetime.datetime` or a stock `tz.datetimeobject`; `Ok(None)`
/// means "call the Python function" (other types, or state that can't be
/// read natively).
///
/// Stock: convert iff `use_tz` (or `settings.USE_TZ` when None),
/// `value.utcoffset() is not None` and
/// `getattr(value, "convert_to_local_time", True)` (absent on an exact
/// datetime), via `value.astimezone(tz)` with
/// `tz = getattr(_active, "value", get_default_timezone())`. The active
/// zone is read from `timezone._active`'s contextvar (~0.2 µs) instead of
/// the asgiref `Local.__getattr__` chain (~5 µs).
/// `datetime.timezone.utc` singleton (cached once per process).
pub(crate) fn py_utc(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static UTC: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    Ok(UTC
        .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
            Ok(py
                .import("datetime")?
                .getattr("timezone")?
                .getattr("utc")?
                .unbind())
        })?
        .bind(py))
}

pub(crate) fn template_localtime_exact<'py>(
    rctx: &Rctx<'py>,
    value: &Bound<'py, PyAny>,
    use_tz: Option<bool>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    use pyo3::types::{PyDate, PyDateTime, PyTzInfoAccess};
    let py = value.py();
    // Exact `datetime.date` (not `datetime.datetime`): `isinstance(value, datetime)`
    // is False in stock `template_localtime`, so it is always the identity.
    if std::ptr::eq(
        crate::render::value::type_ptr(value),
        py.get_type::<PyDate>().as_ptr().cast(),
    ) {
        return Ok(Some(value.clone()));
    }
    if !is_stock_datetime(value) {
        return Ok(None);
    }
    let dt = value.cast::<PyDateTime>()?;
    // tzinfo None ⇒ utcoffset() None ⇒ naive ⇒ identity.
    let Some(tzinfo) = dt.get_tzinfo() else {
        return Ok(Some(value.clone()));
    };
    let use_tz = match use_tz {
        Some(b) => b,
        None => match rctx.env_use_tz_setting()? {
            Some(b) => b,
            None => return Ok(None),
        },
    };
    if !use_tz {
        return Ok(Some(value.clone()));
    }
    let utc = py_utc(py)?;
    let is_utc = tzinfo.is(utc);
    if !is_utc && value.call_method0(pyo3::intern!(py, "utcoffset"))?.is_none() {
        return Ok(Some(value.clone()));
    }
    let is_exact_dt = std::ptr::eq(
        crate::render::value::type_ptr(value),
        py.get_type::<PyDateTime>().as_ptr().cast(),
    );
    if !is_exact_dt {
        match value.getattr_opt(pyo3::intern!(py, "convert_to_local_time"))? {
            Some(c) if !c.is_truthy()? => return Ok(Some(value.clone())),
            _ => {}
        }
    }
    let Some(tz) = rctx.env_current_tz()? else {
        return Ok(None);
    };
    // Exact `datetime` already in `datetime.timezone.utc` targeting UTC:
    // `astimezone(utc)` produces an identical value, so skip the Python call.
    if is_exact_dt && is_utc && tz.is(utc) {
        return Ok(Some(value.clone()));
    }
    // 1-entry cache for repeated filters on the same immutable `datetime`
    // and target timezone (e.g. `{{ d|date:'c' }} {{ d|date:"N j, Y" }} {{ d|time:"H:i" }}`).
    type AstzMemo = Option<(Py<PyAny>, Py<PyAny>, Py<PyAny>)>;
    thread_local! {
        static LAST_ASTZ: RefCell<AstzMemo> = const { RefCell::new(None) };
    }
    if is_exact_dt {
        let hit = LAST_ASTZ.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|(d, z, _)| d.bind(py).is(value) && z.bind(py).is(&tz))
                .map(|(_, _, r)| r.clone_ref(py))
        });
        if let Some(r) = hit {
            return Ok(Some(r.into_bound(py)));
        }
    }
    let res = value.call_method1(pyo3::intern!(py, "astimezone"), (&tz,))?;
    if is_exact_dt {
        LAST_ASTZ.with(|c| {
            *c.borrow_mut() = Some((
                value.clone().unbind(),
                tz.clone().unbind(),
                res.clone().unbind(),
            ));
        });
    }
    Ok(Some(res))
}

/// `django.utils.timezone.get_current_timezone()` with `_active` read from
/// its contextvar; `Ok(None)` when that can't be done natively.
pub(crate) fn current_timezone(py: Python<'_>) -> PyResult<Option<Bound<'_, PyAny>>> {
    static TZ_MOD: PyOnceLock<(Py<PyDict>, Py<PyAny>)> = PyOnceLock::new();
    type DefTzMemo = Option<(String, Py<PyAny>)>;
    thread_local! {
        static LAST_DEF_TZ: RefCell<DefTzMemo> = const { RefCell::new(None) };
    }
    let Some(cvar) = TZ_ACTIVE.cvar(py) else {
        return Ok(None);
    };
    let Some(active) = local_value(py, &cvar) else {
        return Ok(None);
    };
    let (globals, stock_gdt) = TZ_MOD.get_or_try_init(py, || -> PyResult<_> {
        let m = py.import("django.utils.timezone")?;
        let gdt = m.getattr("get_default_timezone")?.unbind();
        Ok((m.dict().unbind(), gdt))
    })?;
    let Some(gdt) = globals
        .bind(py)
        .get_item(pyo3::intern!(py, "get_default_timezone"))?
    else {
        return Ok(None);
    };
    let is_stock = gdt.is(stock_gdt.bind(py));
    // Stock evaluates the `getattr` default eagerly, which is only observable
    // if `get_default_timezone` has been patched/mocked; skip calling the
    // pure stock `@lru_cache` function when an active timezone is set.
    if let Some(tz) = active {
        if is_stock {
            return Ok(Some(tz));
        }
        let _ = gdt.call0()?;
        return Ok(Some(tz));
    }
    if is_stock {
        if let Some(tz_setting) = setting(py, "TIME_ZONE") {
            if let Ok(s) = tz_setting.cast_exact::<PyString>() {
                if let Ok(name) = s.to_str() {
                    let hit = LAST_DEF_TZ.with(|c| {
                        c.borrow()
                            .as_ref()
                            .filter(|(n, _)| n == name)
                            .map(|(_, z)| z.clone_ref(py))
                    });
                    if let Some(z) = hit {
                        return Ok(Some(z.into_bound(py)));
                    }
                    let z = gdt.call0()?;
                    LAST_DEF_TZ.with(|c| {
                        *c.borrow_mut() = Some((name.to_string(), z.clone().unbind()));
                    });
                    return Ok(Some(z));
                }
            }
        }
    }
    Ok(Some(gdt.call0()?))
}

/// `django.utils.formats.get_format(format_type, lang, use_l10n=use_l10n)`
/// with `lang` already resolved the way stock resolves it (`get_language()`
/// when localizing, else `None`). A hit reads the live
/// `formats._format_cache` entry directly (the module global is rebound by
/// `reset_format_cache`, so it is re-read per call); a miss calls the real
/// `get_format`, which populates it.
pub(crate) fn get_format<'py>(
    py: Python<'py>,
    format_type: &str,
    lang: Option<&str>,
    use_l10n: bool,
) -> PyResult<Bound<'py, PyAny>> {
    static FORMATS: PyOnceLock<Py<PyDict>> = PyOnceLock::new();
    static GET_FORMAT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    struct FormatKeyCache {
        lang: Option<String>,
        entries: Vec<(String, Py<pyo3::types::PyTuple>)>,
    }
    thread_local! {
        static KEY_CACHE: RefCell<FormatKeyCache> = const {
            RefCell::new(FormatKeyCache {
                lang: None,
                entries: Vec::new(),
            })
        };
    }
    let globals = FORMATS
        .get_or_try_init(py, || -> PyResult<Py<PyDict>> {
            Ok(py.import("django.utils.formats")?.dict().unbind())
        })?
        .bind(py);
    let key = KEY_CACHE.with(|c| {
        let c = c.borrow();
        if c.lang.as_deref() == lang {
            for (ft, tup) in &c.entries {
                if ft == format_type {
                    return Some(tup.bind(py).clone());
                }
            }
        }
        None
    });
    let key = match key {
        Some(k) => k,
        None => {
            let k = (PyString::intern(py, format_type), lang).into_pyobject(py)?;
            KEY_CACHE.with(|c| {
                let mut c = c.borrow_mut();
                if c.lang.as_deref() != lang {
                    c.lang = lang.map(ToString::to_string);
                    c.entries.clear();
                }
                if c.entries.len() < 32 {
                    c.entries.push((format_type.to_string(), k.clone().unbind()));
                }
            });
            k
        }
    };
    if let Some(cache) = globals.get_item(pyo3::intern!(py, "_format_cache"))? {
        if let Ok(cache) = cache.cast::<PyDict>() {
            if let Some(v) = cache.get_item(&key)? {
                return Ok(v);
            }
        }
    }
    let f = GET_FORMAT
        .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
            Ok(py.import("django.utils.formats")?.getattr("get_format")?.unbind())
        })?
        .bind(py);
    let kw = PyDict::new(py);
    kw.set_item(pyo3::intern!(py, "use_l10n"), use_l10n)?;
    f.call((format_type, lang), Some(&kw))
}

/// The `contextvars.ContextVar` backing a module-global `asgiref.local.Local`
/// (`local._storage._data`).
///
/// Django rebinds some of these globals at runtime (`trans_real._active =
/// Local()` on `setting_changed` and in the translation autoreloader), so
/// the global is re-read on every call and the cvar is re-derived whenever
/// it names a different `Local` object.
pub(crate) type LocalSlotCache = RefCell<Option<(Py<PyAny>, Py<PyAny>)>>;

pub(crate) struct LocalSlot {
    module: &'static str,
    name: &'static str,
    dict: PyOnceLock<(Py<PyDict>, Py<PyString>)>,
    tls: &'static std::thread::LocalKey<LocalSlotCache>,
}

impl LocalSlot {
    pub(crate) const fn new(
        module: &'static str,
        name: &'static str,
        tls: &'static std::thread::LocalKey<LocalSlotCache>,
    ) -> Self {
        Self {
            module,
            name,
            dict: PyOnceLock::new(),
            tls,
        }
    }

    /// The current cvar; `None` if the global is missing or not shaped like
    /// a contextvar-backed `Local`.
    pub(crate) fn cvar<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyAny>> {
        let (dict, key) = self
            .dict
            .get_or_try_init(py, || -> PyResult<(Py<PyDict>, Py<PyString>)> {
                Ok((
                    py.import(self.module)?.dict().unbind(),
                    PyString::intern(py, self.name).unbind(),
                ))
            })
            .ok()?;
        let local = dict.bind(py).get_item(key.bind(py)).ok()??;
        if let Some(hit) = self.tls.with(|slot| {
            slot.borrow()
                .as_ref()
                .filter(|(l, _)| l.bind(py).is(&local))
                .map(|(_, c)| c.bind(py).clone())
        }) {
            return Some(hit);
        }
        let cvar = local
            .getattr(pyo3::intern!(py, "_storage"))
            .ok()?
            .getattr(pyo3::intern!(py, "_data"))
            .ok()?;
        self.tls.with(|slot| {
            *slot.borrow_mut() = Some((local.unbind(), cvar.clone().unbind()));
        });
        Some(cvar)
    }
}

thread_local! {
    static TRANS_ACTIVE_TLS: LocalSlotCache = const { RefCell::new(None) };
    static TZ_ACTIVE_TLS: LocalSlotCache = const { RefCell::new(None) };
}

pub(crate) static TRANS_ACTIVE: LocalSlot = LocalSlot::new(
    "django.utils.translation.trans_real",
    "_active",
    &TRANS_ACTIVE_TLS,
);
pub(crate) static TZ_ACTIVE: LocalSlot =
    LocalSlot::new("django.utils.timezone", "_active", &TZ_ACTIVE_TLS);

/// Cached Python utilities used by the native filter bodies. One process
/// wide init; `PyOnceLock` (GIL-safe) like `value::HELPERS`.
pub(crate) struct Utils {
    pub escape: Py<PyAny>,
    pub escapejs: Py<PyAny>,
    pub json_script: Py<PyAny>,
    pub linebreaks: Py<PyAny>,
    pub urlize: Py<PyAny>,
    pub normalize_newlines: Py<PyAny>,
    pub wrap: Py<PyAny>,
    pub slugify: Py<PyAny>,
    pub phone2numeric: Py<PyAny>,
    pub truncator: Py<PyAny>,
    pub strip_tags: Py<PyAny>,
    pub iri_to_uri: Py<PyAny>,
    pub quote: Py<PyAny>,
    pub choice: Py<PyAny>,
    pub pformat: Py<PyAny>,
    pub gettext: Py<PyAny>,
    pub pgettext: Py<PyAny>,
    pub date_format: Py<PyAny>,
    pub time_format: Py<PyAny>,
    pub df_format: Py<PyAny>,
    pub df_time_format: Py<PyAny>,
    pub timesince: Py<PyAny>,
    pub timeuntil: Py<PyAny>,
    pub float_builtin: Py<PyAny>,
    pub slice_builtin: Py<PyAny>,
    pub title_lower_re: regex::Regex,
    pub title_digit_re: regex::Regex,
    pub types_generator: Py<PyAny>,
    /// 6.1+ `center` uses `f"{value:^{width}}"` (odd pad RIGHT); 5.2 uses
    /// `str.center` (odd pad LEFT).
    pub center_via_format: bool,
}

static UTILS: PyOnceLock<Utils> = PyOnceLock::new();

pub(crate) fn is_ve(py: Python<'_>, e: &PyErr) -> bool {
    is_err::<pyo3::exceptions::PyValueError>(py, e)
}

pub(crate) fn is_te(py: Python<'_>, e: &PyErr) -> bool {
    is_err::<pyo3::exceptions::PyTypeError>(py, e)
}

pub(crate) fn is_ae(py: Python<'_>, e: &PyErr) -> bool {
    is_err::<pyo3::exceptions::PyAttributeError>(py, e)
}

pub(crate) fn is_ie(py: Python<'_>, e: &PyErr) -> bool {
    is_err::<pyo3::exceptions::PyIndexError>(py, e)
}

pub(crate) fn utils(py: Python<'_>) -> PyResult<&Utils> {
    UTILS.get_or_try_init(py, || -> PyResult<Utils> {
        let html_mod = py.import("django.utils.html")?;
        let text = py.import("django.utils.text")?;
        let encoding = py.import("django.utils.encoding")?;
        let formats = py.import("django.utils.formats")?;
        let dateformat = py.import("django.utils.dateformat")?;
        let timesince_mod = py.import("django.utils.timesince")?;
        Ok(Utils {
            escape: html_mod.getattr("escape")?.unbind(),
            escapejs: html_mod.getattr("escapejs")?.unbind(),
            json_script: html_mod.getattr("json_script")?.unbind(),
            linebreaks: html_mod.getattr("linebreaks")?.unbind(),
            urlize: html_mod.getattr("urlize")?.unbind(),
            normalize_newlines: text.getattr("normalize_newlines")?.unbind(),
            wrap: text.getattr("wrap")?.unbind(),
            slugify: text.getattr("slugify")?.unbind(),
            phone2numeric: text.getattr("phone2numeric")?.unbind(),
            truncator: text.getattr("Truncator")?.unbind(),
            strip_tags: html_mod.getattr("strip_tags")?.unbind(),
            iri_to_uri: encoding.getattr("iri_to_uri")?.unbind(),
            quote: py.import("urllib.parse")?.getattr("quote")?.unbind(),
            choice: py.import("random")?.getattr("choice")?.unbind(),
            pformat: py.import("pprint")?.getattr("pformat")?.unbind(),
            gettext: py
                .import("django.utils.translation")?
                .getattr("gettext")?
                .unbind(),
            pgettext: py
                .import("django.utils.translation")?
                .getattr("pgettext")?
                .unbind(),
            date_format: formats.getattr("date_format")?.unbind(),
            time_format: formats.getattr("time_format")?.unbind(),
            df_format: dateformat.getattr("format")?.unbind(),
            df_time_format: dateformat.getattr("time_format")?.unbind(),
            timesince: timesince_mod.getattr("timesince")?.unbind(),
            timeuntil: timesince_mod.getattr("timeuntil")?.unbind(),
            float_builtin: py.eval(c"float", None, None)?.unbind(),
            slice_builtin: py.eval(c"slice", None, None)?.unbind(),
            title_lower_re: regex::Regex::new(r"([a-z])'([A-Z])").map_err(|e| {
                pyo3::exceptions::PyRuntimeError::new_err(format!("title regex: {e}"))
            })?,
            title_digit_re: regex::Regex::new(r"\d([A-Z])").map_err(|e| {
                pyo3::exceptions::PyRuntimeError::new_err(format!("title regex: {e}"))
            })?,
            types_generator: py.import("types")?.getattr("GeneratorType")?.unbind(),
            center_via_format: {
                let ver = py.import("django")?.getattr("VERSION")?;
                let major: i64 = ver.get_item(0)?.extract()?;
                let minor: i64 = ver.get_item(1)?.extract()?;
                (major, minor) >= (6, 1)
            },
        })
    })
}
