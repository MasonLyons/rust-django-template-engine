//! Render ports of the "simple" built-in tags from
//! `django/template/defaulttags.py`: `CsrfTokenNode`, `DebugNode`, `NowNode`,
//! `LoremNode`, `SpacelessNode`, `TemplateTagNode`, `FirstOfNode`,
//! `WidthRatioNode`, `URLNode`, `RegroupNode`.

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::exceptions::PyAttributeError;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PyString, PyTuple};

use std::cell::RefCell;
use std::collections::HashMap;

use super::{annotate, expr_res, expr_res_ign, fns, py_str_of, TagPayload};
use crate::error::syntax_error;
use crate::filters::{LocalSlot, TRANS_ACTIVE};

static URLCONFS: LocalSlot = LocalSlot::new("django.urls.base", "_urlconfs");
static PREFIXES: LocalSlot = LocalSlot::new("django.urls.base", "_prefixes");
use crate::render::context::Rctx;
use crate::render::value::{self, helpers};

// --- python bits cached per process -----------------------------------------

struct Bits {
    timezone: Py<PyAny>,
    datetime: Py<PyAny>,
    float: Py<PyAny>,
    round: Py<PyAny>,
    reverse: Py<PyAny>,
    get_resolver: Py<PyAny>,
    thread_ident: Py<PyAny>,
    settings: Py<PyAny>,
    safe_string: Py<PyAny>,
    no_reverse_match: Py<PyAny>,
    grouped_result: Py<PyAny>,
    pformat: Py<PyAny>,
    sys_modules: Py<PyAny>,
}

static BITS: PyOnceLock<Bits> = PyOnceLock::new();

fn bits(py: Python<'_>) -> PyResult<&'static Bits> {
    BITS.get_or_try_init(py, || -> PyResult<Bits> {
        Ok(Bits {
            timezone: py.import("django.utils.timezone")?.unbind().into(),
            datetime: py.import("datetime")?.getattr("datetime")?.unbind(),
            float: py.import("builtins")?.getattr("float")?.unbind(),
            round: py.import("builtins")?.getattr("round")?.unbind(),
            reverse: py.import("django.urls")?.getattr("reverse")?.unbind(),
            get_resolver: py.import("django.urls")?.getattr("get_resolver")?.unbind(),
            thread_ident: py.import("threading")?.getattr("get_ident")?.unbind(),
            settings: py.import("django.conf")?.getattr("settings")?.unbind(),
            safe_string: py
                .import("django.utils.safestring")?
                .getattr("SafeString")?
                .unbind(),
            no_reverse_match: py
                .import("django.urls")?
                .getattr("NoReverseMatch")?
                .unbind(),
            grouped_result: py
                .import("collections")?
                .getattr("namedtuple")?
                .call(("GroupedResult", ["grouper", "list"]), None)?
                .unbind(),
            pformat: py.import("pprint")?.getattr("pformat")?.unbind(),
            sys_modules: py.import("sys")?.getattr("modules")?.unbind(),
        })
    })
}

// ---------------------------------------------------------------------------

/// `CsrfTokenNode.render`.
pub(crate) fn csrf(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Csrf { token } = p else {
        return Ok(());
    };
    let start = out.len();
    let res = do_csrf(rctx, out);
    if let Err(e) = &res {
        out.truncate(start);
        annotate(rctx, e, token);
    }
    res
}

fn do_csrf(rctx: &mut Rctx<'_>, out: &mut String) -> PyResult<()> {
    let py = rctx.py();
    let f = fns(py)?;
    let csrf_token = rctx
        .get_key(pyo3::intern!(py, "csrf_token"))?
        .filter(|v| !v.is_none());
    if let Some(t) = csrf_token {
        // Common case natively: an exact `str`/`SafeString` token other
        // than the sentinel — `format_html` is `conditional_escape` + plain
        // `str.format` substitution (`format(str, "")` is the identity).
        if let Ok(s) = t.cast::<PyString>() {
            let exact = t.is_exact_instance_of::<PyString>()
                || t.get_type().as_ptr() == helpers(py)?.safe_string.bind(py).as_ptr();
            if exact {
                if let Ok(rs) = s.to_str() {
                    if !rs.is_empty() && rs != "NOTPROVIDED" {
                        out.push_str(r#"<input type="hidden" name="csrfmiddlewaretoken" value=""#);
                        value::conditional_escape_into(&t, out)?;
                        out.push_str(r#"">"#);
                        return Ok(());
                    }
                }
            }
        }
        if t.is_truthy()? {
            if t.eq(PyString::new(py, "NOTPROVIDED"))? {
                let v = f.format_html.bind(py).call0()?;
                out.push_str(&v.str()?.to_string_lossy());
                return Ok(());
            }
            let v = f.format_html.bind(py).call1((
                PyString::new(
                    py,
                    r#"<input type="hidden" name="csrfmiddlewaretoken" value="{}">"#,
                ),
                &t,
            ))?;
            out.push_str(&v.str()?.to_string_lossy());
            return Ok(());
        }
    }
    if f.settings.bind(py).getattr(pyo3::intern!(py, "DEBUG"))?.is_truthy()? {
        let ver61 = rctx
            .engine
            .getattr(pyo3::intern!(py, "ver"))
            .map(|v| v.eq("6.1").unwrap_or(false))
            .unwrap_or(false);
        let msg = if ver61 {
            "A {% csrf_token %} was used in a template, but the context did not provide the value. This is usually caused by not using RequestContext."
        } else {
            "A {% csrf_token %} was used in a template, but the context did not provide the value.  This is usually caused by not using RequestContext."
        };
        let _ = f.warnings.bind(py).call_method1("warn", (msg,));
    }
    Ok(())
}

/// `DebugNode.render`.
pub(crate) fn debug(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Debug { token } = p else {
        return Ok(());
    };
    let res = do_debug(rctx);
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

fn do_debug(rctx: &Rctx<'_>) -> PyResult<String> {
    let py = rctx.py();
    let f = fns(py)?;
    if !f.settings.bind(py).getattr("DEBUG")?.is_truthy()? {
        return Ok(String::new());
    }
    let b = bits(py)?;
    let mut out = String::new();
    // `for val in context` == reversed(dicts), builtins layer included.
    for d in rctx.dicts().iter().rev() {
        let pf = b.pformat.bind(py).call1((d,))?;
        let esc = f.escape.bind(py).call1((pf,))?;
        out.push_str(&py_str_of(&esc)?);
    }
    out.push_str("\n\n");
    let pf = b.pformat.bind(py).call1((b.sys_modules.bind(py),))?;
    let esc = f.escape.bind(py).call1((pf,))?;
    out.push_str(&py_str_of(&esc)?);
    Ok(out)
}

/// `NowNode.render`.
pub(crate) fn now(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Now {
        fmt, asvar, token, ..
    } = p
    else {
        return Ok(());
    };
    let res = (|| -> PyResult<String> {
        let py = rctx.py();
        let b = bits(py)?;
        let f = fns(py)?;
        let tz = if f.settings.bind(py).getattr("USE_TZ")?.is_truthy()? {
            match crate::filters::current_timezone(py)? {
                Some(tz) => Some(tz),
                None => Some(b.timezone.bind(py).call_method0("get_current_timezone")?),
            }
        } else {
            None
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("tz", tz)?;
        let dt = b.datetime.bind(py).call_method("now", (), Some(&kwargs))?;
        let formatted =
            crate::filters::dates::date(rctx, &dt, &[PyString::new(py, fmt).into_any()], None)?;
        if let Some(name) = asvar {
            rctx.set_item(name, &formatted)?;
            Ok(String::new())
        } else {
            py_str_of(&formatted)
        }
    })();
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

/// i18n `TranslateNode.render` for a literal msgid: the lazy
/// `gettext_lazy(msgid)` renders as `gettext(msgid)` (`SafeString` msgid, so
/// `conditional_escape` leaves it alone), then `%%` → `%`; `as var` stores
/// the `mark_safe`d result.
pub(crate) fn translate(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Translate { msgid, asvar, token } = p else {
        return Ok(());
    };
    let res = (|| -> PyResult<Option<String>> {
        let py = rctx.py();
        let translated = crate::filters::gettext_safe(py, msgid)?;
        let value = translated.to_str()?.replace("%%", "%");
        if let Some(name) = asvar {
            let v = crate::render::value::mark_safe_bound(&PyString::new(py, &value).into_any())?;
            rctx.set_item(name, &v)?;
            return Ok(None);
        }
        Ok(Some(value))
    })();
    match res {
        Ok(s) => {
            if let Some(s) = s {
                out.push_str(&s);
            }
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

/// `LoremNode.render`.
pub(crate) fn lorem(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Lorem {
        count,
        method,
        common,
        token,
    } = p
    else {
        return Ok(());
    };
    let res = (|| -> PyResult<String> {
        let py = rctx.py();
        // module attributes resolved per render (mock-patching friendly).
        let lib = py.import("django.utils.lorem_ipsum")?;
        let cnt = expr_res(rctx, count)
            .and_then(|v| helpers(py)?.int_builtin.bind(py).call1((v,)));
        let count_obj = match cnt {
            Ok(c) => c,
            Err(e)
                if e.is_instance_of::<pyo3::exceptions::PyValueError>(py)
                    || e.is_instance_of::<pyo3::exceptions::PyTypeError>(py) =>
            {
                PyInt::new(py, 1).into_any().clone()
            }
            Err(e) => return Err(e),
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("common", PyBool::new(py, *common))?;
        if method == "w" {
            let v = lib.getattr("words")?.call((count_obj,), Some(&kwargs))?;
            return py_str_of(&v);
        }
        let paras = lib.getattr("paragraphs")?.call((count_obj,), Some(&kwargs))?;
        let mut items: Vec<String> = Vec::new();
        for item in paras.try_iter()? {
            let s = py_str_of(&item?)?;
            if method == "p" {
                items.push(format!("<p>{s}</p>"));
            } else {
                items.push(s);
            }
        }
        Ok(items.join("\n\n"))
    })();
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

/// Whitespace test matching Python's `re` `\s` for `str` patterns (i.e.
/// `str.isspace()`): Unicode `White_Space` plus the legacy C0 separators
/// U+001C..U+001F, which Python counts but `char::is_whitespace` does not.
pub(crate) fn py_ws(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `django.utils.html.strip_spaces_between_tags` = `re.sub(r">\s+<", "><", s)`.
/// Greedy `\s+` never needs backtracking (`<` is not whitespace) and matches
/// cannot overlap, so one linear scan is exact.
pub(crate) fn strip_spaces_between_tags(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '>' {
            let mut j = i + 1;
            while j < chars.len() && py_ws(chars[j]) {
                j += 1;
            }
            if j > i + 1 && j < chars.len() && chars[j] == '<' {
                out.push_str("><");
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `SpacelessNode.render`.
pub(crate) fn spaceless(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Spaceless { body, lit, token } = p else {
        return Ok(());
    };
    // Decide on first render (parse stays scan-only): a literal body has a
    // context-independent final string.
    if let Some(s) = lit.get_or_init(|| crate::tags::parse::literal_spaceless(body)) {
        out.push_str(s);
        return Ok(());
    }
    let res = (|| -> PyResult<String> {
        let mut buf = String::new();
        crate::nodes::render_list(rctx, body, &mut buf)?;
        Ok(strip_spaces_between_tags(buf.trim_matches(py_ws)))
    })();
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

/// `TemplateTagNode.render`.
pub(crate) fn templatetag(_rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) {
    let TagPayload::Templatetag { arg, .. } = p else {
        return;
    };
    out.push_str(match arg.as_str() {
        "openblock" => "{%",
        "closeblock" => "%}",
        "openvariable" => "{{",
        "closevariable" => "}}",
        "openbrace" => "{",
        "closebrace" => "}",
        "opencomment" => "{#",
        "closecomment" => "#}",
        _ => "",
    });
}

/// `FirstOfNode.render`.
pub(crate) fn first_of(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::FirstOf {
        vars, asvar, token, ..
    } = p
    else {
        return Ok(());
    };
    let start = out.len();
    let res = (|| -> PyResult<()> {
        for v in vars {
            let value = expr_res_ign(rctx, v, true)?;
            if value.is_truthy()? {
                if let Some(name) = asvar {
                    let first = value::render_value_in_context(rctx, &value)?;
                    rctx.set_item(name, &PyString::new(rctx.py(), &first).into_any())?;
                } else {
                    value::render_value_in_context_into(rctx, &value, out)?;
                }
                return Ok(());
            }
        }
        if let Some(name) = asvar {
            rctx.set_item(name, &PyString::new(rctx.py(), "").into_any())?;
        }
        Ok(())
    })();
    if let Err(e) = &res {
        out.truncate(start);
        annotate(rctx, e, token);
    }
    res
}

/// `WidthRatioNode.render`.
#[allow(clippy::many_single_char_names)] // h/b mirror the stock helper pairs
pub(crate) fn width_ratio(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::WidthRatio {
        val,
        max,
        width,
        asvar,
        token,
    } = p
    else {
        return Ok(());
    };
    let res = (|| -> PyResult<String> {
        let py = rctx.py();
        let h = helpers(py)?;
        let b = bits(py)?;
        let resolved = (|| -> PyResult<(Bound<'_, PyAny>, Bound<'_, PyAny>, Bound<'_, PyAny>)> {
            let value = expr_res(rctx, val)?;
            let max_value = expr_res(rctx, max)?;
            let mw_obj = expr_res(rctx, width)?;
            let mw = h.int_builtin.bind(py).call1((mw_obj,))?;
            Ok((value, max_value, mw))
        })();
        let (value, max_value, max_width) = match resolved {
            Ok(t) => t,
            Err(e) if value::is_var_does_not_exist(py, &e) => return Ok(String::new()),
            Err(e)
                if e.is_instance_of::<pyo3::exceptions::PyValueError>(py)
                    || e.is_instance_of::<pyo3::exceptions::PyTypeError>(py) =>
            {
                return Err(syntax_error(py, "widthratio final argument must be a number"));
            }
            Err(e) => return Err(e),
        };
        // Exact-number fast path over the resolved values: stock computes
        // `str(round(float(v) / float(m) * w))`; IEEE doubles and
        // round-half-to-even match bit-for-bit (Python `round()` on a
        // float with no digits is banker's rounding of the binary value,
        // and results below 2**53 are exact ints either way). m == 0 hits
        // stock's ZeroDivisionError branch (result 0) before anything
        // else. Bools/strings/Decimals/big ints, widths beyond i32, and
        // results >= 2**53 (incl. NaN/inf) fall through to Python.
        let mut result: Option<String> = None;
        if let (Ok(v), Ok(m), Ok(w)) = (
            value.extract::<f64>(),
            max_value.extract::<f64>(),
            max_width.extract::<i32>(),
        ) {
            if m == 0.0 {
                result = Some("0".to_string());
            } else {
                let r = (v / m * f64::from(w)).round_ties_even();
                if r.abs() < 9_007_199_254_740_992.0 {
                    #[allow(clippy::cast_possible_truncation)] // |r| < 2**53 above
                    {
                        result = Some((r as i64).to_string());
                    }
                }
            }
        }
        let result = match result {
            Some(s) => s,
            // float(value), float(max_value), (v/m)*mw, str(round(ratio)) —
            // in Python, so OverflowError / big ints behave.
            None => (|| -> PyResult<String> {
                let v = b.float.bind(py).call1((value,))?;
                let m = b.float.bind(py).call1((max_value,))?;
                let ratio = v.div(&m)?.mul(&max_width)?;
                py_str_of(&b.round.bind(py).call1((ratio,))?)
            })()
            .or_else(|e| {
                if e.is_instance_of::<pyo3::exceptions::PyZeroDivisionError>(py) {
                    Ok("0".to_string())
                } else if e.is_instance_of::<pyo3::exceptions::PyValueError>(py)
                    || e.is_instance_of::<pyo3::exceptions::PyTypeError>(py)
                    || e.is_instance_of::<pyo3::exceptions::PyOverflowError>(py)
                {
                    Ok(String::new())
                } else {
                    Err(e)
                }
            })?,
        };
        if let Some(name) = asvar {
            rctx.set_item(name, &PyString::new(py, &result).into_any())?;
            Ok(String::new())
        } else {
            Ok(result)
        }
    })();
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

// --- `{% url %}` reverse memo ------------------------------------------------
//
// Stock `reverse(viewname, args=…, kwargs=…, current_app=…)` reduces to
// `resolver._reverse_with_prefix(viewname, prefix, *args)` whenever the
// view name is an exact `str` with no ':' — the namespace loop is then
// provably empty (`ns_pattern` stays ""), `current_app` is never read, and
// no `get_ns_resolver` call happens. That result is a pure function of
// (resolver object, script prefix, language, view string, args):
// - `set_urlconf`, a `ROOT_URLCONF` change and `clear_url_caches` all
//   rotate or drop the resolver *object* (`get_resolver` is an lru_cache
//   wrapper), so pointer identity is a sound staleness check — a strong ref
//   is kept so a compared pointer can never name a recycled object;
// - `activate`/`deactivate` change the language, which re-buckets
//   `reverse_dict` inside a live resolver, so language is compared by value;
// - `set_script_prefix` stores a per-thread prefix used verbatim as
//   `_prefix`, also compared by value.
// The env is read through the `asgiref` contextvars behind `get_urlconf` /
// `get_script_prefix` / `get_language` (their `Local.__getattr__` costs
// ~6 us per access) and compared against a memo entry; a miss pays one
// direct `_reverse_with_prefix` call, a hit pays a dict lookup. `reverse`
// also raises `ValueError` when args and kwargs are both non-empty; the
// fast path requires empty kwargs so that branch stays unreachable.

/// Memo key for one reverse arg: exact `int` (bounded) or exact `str`.
/// Other objects (bool, lazy str, model instances with `__str__`) fall
/// through to the stock call so their conversion semantics are unchanged.
#[derive(PartialEq, Eq, Hash)]
enum ArgKey {
    Int(i64),
    Str(String),
}

#[derive(PartialEq, Eq, Hash)]
struct ReverseKey {
    view: String,
    args: Vec<ArgKey>,
}

/// Environment inputs a cached URL was computed under. `resolver` is
/// compared by pointer identity (kept alive by this strong ref); the rest
/// by `==`.
struct ReverseEnv {
    resolver: Py<PyAny>,
    prefix: Py<PyString>,
    language: Py<PyAny>,
}

struct UrlMemo {
    env: ReverseEnv,
    map: HashMap<ReverseKey, String>,
}

const URL_MEMO_CAP: usize = 4096;

thread_local! {
    // Sentinel env that never matches a real resolver; replaced on first use.
    static URL_MEMO: RefCell<Option<UrlMemo>> = const { RefCell::new(None) };
}

/// Read `data["value"]` from an `asgiref.local._CVar` `ContextVar` (already
/// imported by `Bits`), replicating `_CVar._storage()`: storage tagged to
/// another thread was merely inherited and must stay invisible. `None`
/// means the value is unset (stock `getattr(..., default)` path).
fn cvar_value<'py>(
    py: Python<'_>,
    cvar: &Bound<'py, PyAny>,
    ident: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let storage = cvar.call_method1("get", (py.None(),))?;
    if storage.is_none() {
        return Ok(None);
    }
    let tid = match storage.getattr("thread_id") {
        Ok(t) => t,
        Err(e) if e.is_instance_of::<PyAttributeError>(py) => return Ok(None),
        Err(e) => return Err(e),
    };
    if !tid.eq(ident)? {
        return Ok(None);
    }
    let data = storage.getattr("data")?.cast_into::<PyDict>()?;
    data.get_item("value")
}

/// Exact `str` or exact `SafeString` (lexer output for literals; its
/// `__str__`/`__eq__`/`__hash__` are the content), so content-keyed memoing
/// matches stock's by-value `reverse_dict` lookup. Any other type bails.
fn str_like(py: Python<'_>, b: &Bits, obj: &Bound<'_, PyAny>) -> bool {
    let p = obj.get_type().as_ptr();
    p == py.get_type::<PyString>().as_ptr() || p == b.safe_string.bind(py).as_ptr()
}

fn reverse_fast<'py>(
    py: Python<'py>,
    b: &Bits,
    view_name: &Bound<'py, PyAny>,
    arg_objs: &[Bound<'py, PyAny>],
    // Bail unless the view is an exact `str` without ':' and every arg is
    // a plain int/str — see block comment.
) -> PyResult<Option<String>> {
    if !str_like(py, b, view_name) {
        return Ok(None);
    }
    let view = view_name.cast::<PyString>()?.to_str()?;
    if view.contains(':') {
        return Ok(None);
    }
    let mut keys: Vec<ArgKey> = Vec::with_capacity(arg_objs.len());
    for a in arg_objs {
        match arg_key(py, b, a)? {
            Some(k) => keys.push(k),
            None => return Ok(None),
        }
    }
    // Env: get_urlconf() → get_resolver(urlconf); prefix/language from the
    // contextvars, mirroring stock fallbacks. Any unexpected shape bails.
    let (Some(urlconf_cvar), Some(prefix_cvar), Some(lang_cvar)) =
        (URLCONFS.cvar(py), PREFIXES.cvar(py), TRANS_ACTIVE.cvar(py))
    else {
        return Ok(None);
    };
    let ident = b.thread_ident.bind(py).call0()?;
    let urlconf = cvar_value(py, &urlconf_cvar, &ident)?;
    let resolver = match urlconf.as_ref() {
        Some(u) => b.get_resolver.bind(py).call1((u,))?,
        None => b.get_resolver.bind(py).call1((py.None(),))?,
    };
    let prefix = match cvar_value(py, &prefix_cvar, &ident)? {
        Some(p) => p.cast_into::<PyString>()?,
        None => PyString::new(py, "/").into_any().cast_into::<PyString>()?,
    };
    let mut language = b.settings.bind(py).getattr("LANGUAGE_CODE")?;
    if let Some(active) = cvar_value(py, &lang_cvar, &ident)? {
        if let Ok(l) = active.call_method0("to_language") {
            language = l;
        }
    }
    let key = ReverseKey {
        view: view.into(),
        args: keys,
    };
    let same_env = URL_MEMO.with(|slot| -> PyResult<bool> {
        match slot.borrow().as_ref() {
            Some(m) => Ok(m.env.resolver.as_ptr() == resolver.as_ptr()
                && m.env.prefix.bind(py).as_any().eq(&prefix)?
                && m.env.language.bind(py).as_any().eq(&language)?),
            None => Ok(false),
        }
    })?;
    if same_env {
        if let Some(hit) =
            URL_MEMO.with(|slot| slot.borrow().as_ref().and_then(|m| m.map.get(&key).cloned()))
        {
            return Ok(Some(hit));
        }
    }
    let mut call_args: Vec<Bound<'py, PyAny>> = Vec::with_capacity(arg_objs.len() + 2);
    call_args.push(view_name.clone());
    call_args.push(prefix.as_any().clone());
    call_args.extend_from_slice(arg_objs);
    let args_tuple = PyTuple::new(py, call_args)?;
    let out_obj = resolver.call_method1("_reverse_with_prefix", &args_tuple)?;
    let url = py_str_of(&out_obj)?;
    URL_MEMO.with(|slot| {
        let mut memo = slot.borrow_mut();
        match memo.as_mut() {
            // Environment was verified equal above; same env keeps the map.
            // Otherwise install a fresh map for the new env (bounded churn:
            // an alternating env simply re-memoises).
            Some(m) if same_env => {
                if m.map.len() < URL_MEMO_CAP {
                    m.map.insert(key, url.clone());
                }
            }
            _ => {
                *memo = Some(UrlMemo {
                    env: ReverseEnv {
                        resolver: resolver.unbind(),
                        prefix: prefix.unbind(),
                        language: language.unbind(),
                    },
                    map: {
                        let mut m = HashMap::new();
                        m.insert(key, url.clone());
                        m
                    },
                });
            }
        }
        PyResult::Ok(())
    })?;
    Ok(Some(url))
}

/// Extract a memo key for one reverse arg: exact `int` (bounded) or a
/// `str_like` string. Anything else returns `None` so the caller takes
/// the stock path.
fn arg_key(py: Python<'_>, b: &Bits, obj: &Bound<'_, PyAny>) -> PyResult<Option<ArgKey>> {
    if obj.get_type().as_ptr() == py.get_type::<PyInt>().as_ptr() {
        return Ok(obj.extract::<i64>().ok().map(ArgKey::Int));
    }
    if str_like(py, b, obj) {
        let s: String = obj.cast::<PyString>()?.to_str()?.into();
        return Ok(Some(ArgKey::Str(s)));
    }
    Ok(None)
}

/// `URLNode.render`. The memo only engages for exact-`str` view names
/// without ':' and empty kwargs; every other shape runs the stock path
/// unchanged.
pub(crate) fn url(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Url {
        view,
        args,
        kwargs,
        asvar,
        token,
    } = p
    else {
        return Ok(());
    };
    let res = (|| -> PyResult<String> {
        let py = rctx.py();
        let b = bits(py)?;
        let mut arg_objs = Vec::with_capacity(args.len());
        for a in args {
            arg_objs.push(expr_res(rctx, a)?);
        }
        let kw = PyDict::new(py);
        for (k, v) in kwargs {
            kw.set_item(k, expr_res(rctx, v)?)?;
        }
        let view_name = expr_res(rctx, view)?;
        // Memo fast path; `None` means the shape is not provably
        // equivalent and the stock call below runs unchanged.
        let mut fast = if kwargs.is_empty() {
            match reverse_fast(py, b, &view_name, &arg_objs) {
                Ok(u) => u,
                Err(e) => {
                    if e.is_instance(py, b.no_reverse_match.bind(py)) && asvar.is_some() {
                        Some(String::new())
                    } else {
                        return Err(e);
                    }
                }
            }
        } else {
            None
        };
        if fast.is_none() {
            // Stock: `context.request` (the RequestContext attribute; plain
            // Context raises AttributeError → None), then current_app →
            // resolver_match.namespace → None.
            let mut current_app: Option<Bound<'_, PyAny>> = None;
            if let Ok(request) = rctx.ctx.getattr("request") {
                if let Ok(ca) = request.getattr("current_app") {
                    current_app = Some(ca);
                } else if let Ok(ns) = request
                    .getattr("resolver_match")
                    .and_then(|rm| rm.getattr("namespace"))
                {
                    current_app = Some(ns);
                }
            }
            let call_kwargs = PyDict::new(py);
            call_kwargs.set_item("args", PyList::new(py, &arg_objs)?)?;
            call_kwargs.set_item("kwargs", kw)?;
            call_kwargs.set_item("current_app", current_app)?;
            match b.reverse.bind(py).call((view_name,), Some(&call_kwargs)) {
                Ok(v) => fast = Some(py_str_of(&v)?),
                Err(e) => {
                    if !e.is_instance(py, b.no_reverse_match.bind(py)) {
                        return Err(e);
                    }
                    if asvar.is_none() {
                        return Err(e);
                    }
                }
            }
        }
        let url = fast.unwrap_or_default();
        if let Some(name) = asvar {
            rctx.set_item(name, &PyString::new(py, &url).into_any())?;
            Ok(String::new())
        } else if rctx.autoescape()? {
            value::conditional_escape_str(PyString::new(py, &url).as_any())
        } else {
            Ok(url)
        }
    })();
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

/// `RegroupNode.render`.
pub(crate) fn regroup(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Regroup {
        target,
        expr,
        var_name,
        token,
    } = p
    else {
        return Ok(());
    };
    let res = (|| -> PyResult<String> {
        let py = rctx.py();
        let b = bits(py)?;
        let obj_list = expr_res_ign(rctx, target, true)?;
        if obj_list.is_none() {
            rctx.set_item(var_name, &PyList::empty(py).into_any())?;
            return Ok(String::new());
        }
        // groupby with key=lambda obj: context[var]=obj; expr.resolve.
        let results = PyList::empty(py);
        let mut cur_key: Option<Bound<'_, PyAny>> = None;
        let mut cur_list: Vec<Bound<'_, PyAny>> = Vec::new();
        let flush = |cur_key: &mut Option<Bound<'_, PyAny>>,
                     cur_list: &mut Vec<Bound<'_, PyAny>>|
         -> PyResult<()> {
            if let Some(k) = cur_key.take() {
                let kwargs = PyDict::new(py);
                kwargs.set_item("grouper", k)?;
                kwargs.set_item("list", PyList::new(py, std::mem::take(cur_list))?)?;
                results.append(b.grouped_result.bind(py).call((), Some(&kwargs))?)?;
            }
            Ok(())
        };
        for item in obj_list.try_iter()? {
            let item = item?;
            rctx.set_item(var_name, &item)?;
            let key = expr_res_ign(rctx, expr, true)?;
            match &cur_key {
                Some(k) if k.eq(&key)? => cur_list.push(item),
                _ => {
                    flush(&mut cur_key, &mut cur_list)?;
                    cur_key = Some(key);
                    cur_list.push(item);
                }
            }
        }
        flush(&mut cur_key, &mut cur_list)?;
        rctx.set_item(var_name, &results)?;
        Ok(String::new())
    })();
    match res {
        Ok(s) => {
            out.push_str(&s);
            Ok(())
        }
        Err(e) => {
            annotate(rctx, &e, token);
            Err(e)
        }
    }
}

/// Stock objects behind `StaticNode.handle_simple`.
struct StaticBits {
    /// `StaticNode.__dict__` (a live view): `handle_simple` must still be
    /// the stock classmethod.
    node_dict: Py<PyAny>,
    handle_simple_raw: Py<PyAny>,
    /// Bound `StaticNode.handle_simple` (the Python path).
    handle_simple: Py<PyAny>,
    apps: Py<PyAny>,
    /// `FileSystemStorage.url` and the exact `StaticFilesStorage` class.
    fs_url: Py<PyAny>,
    sf_storage_cls: Py<PyAny>,
    sf_module: Py<PyDict>,
}

fn static_bits(py: Python<'_>) -> PyResult<&'static StaticBits> {
    static B: PyOnceLock<StaticBits> = PyOnceLock::new();
    B.get_or_try_init(py, || -> PyResult<StaticBits> {
        let node = py.import("django.templatetags.static")?.getattr("StaticNode")?;
        let node_dict = node.getattr("__dict__")?;
        let sf = py.import("django.contrib.staticfiles.storage")?;
        Ok(StaticBits {
            handle_simple_raw: node_dict.get_item("handle_simple")?.unbind(),
            node_dict: node_dict.unbind(),
            handle_simple: node.getattr("handle_simple")?.unbind(),
            apps: py.import("django.apps")?.getattr("apps")?.unbind(),
            fs_url: py
                .import("django.core.files.storage")?
                .getattr("FileSystemStorage")?
                .getattr("url")?
                .unbind(),
            sf_storage_cls: sf.getattr("StaticFilesStorage")?.unbind(),
            sf_module: sf.dict().unbind(),
        })
    })
}

/// `apps.is_installed("django.contrib.staticfiles")`, cached per
/// `apps.app_configs` dict (`set_installed_apps` / `unset_installed_apps`
/// swap the dict; the cache holds a reference so identity is reliable).
struct InstalledCache {
    configs: Py<PyAny>,
    len: usize,
    installed: bool,
}

/// `staticfiles_storage.url(path)` results for the stock
/// `StaticFilesStorage`, keyed by `(base_url, path)`: its `url` is
/// `FileSystemStorage.url`, a pure function of those two once the
/// `base_url` cached property is populated (`setting_changed` deletes it,
/// which changes the key).
struct StaticUrlMemo {
    map: HashMap<(String, String), Py<PyAny>>,
}

const STATIC_URL_MEMO_CAP: usize = 4096;

/// `StaticNode.handle_simple(path)`: the real classmethod unless it is the
/// stock one, staticfiles is installed and `staticfiles_storage` is the
/// stock `StaticFilesStorage`, whose `url` results are memoized (first use
/// of each `(base_url, path)` still calls the real `storage.url`).
fn static_handle_simple<'py>(py: Python<'py>, path: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    static INSTALLED: std::sync::Mutex<Option<InstalledCache>> = std::sync::Mutex::new(None);
    static MEMO: std::sync::Mutex<Option<StaticUrlMemo>> = std::sync::Mutex::new(None);
    let Ok(b) = static_bits(py) else {
        return py
            .import("django.templatetags.static")?
            .getattr("StaticNode")?
            .call_method1("handle_simple", (path,));
    };
    let python = || b.handle_simple.bind(py).call1((path,));
    let stock = b
        .node_dict
        .bind(py)
        .get_item("handle_simple")
        .is_ok_and(|h| h.is(b.handle_simple_raw.bind(py)));
    // Exact `str` or `SafeString` (template literals): `FileSystemStorage.url`
    // only uses `str` operations whose results are plain `str` either way.
    let path_str = match path.cast_exact::<PyString>() {
        Ok(s) => s.clone(),
        Err(_) if path.get_type().is(helpers(py)?.safe_string.bind(py)) => {
            path.cast::<PyString>()?.clone()
        }
        Err(_) => return python(),
    };
    if !stock {
        return python();
    }
    // `apps.is_installed("django.contrib.staticfiles")`.
    let apps = b.apps.bind(py);
    let configs = apps.getattr(pyo3::intern!(py, "app_configs"))?;
    let len = configs.len()?;
    let installed = {
        let cached = INSTALLED.lock().ok().and_then(|g| {
            g.as_ref()
                .filter(|c| c.configs.bind(py).is(&configs) && c.len == len)
                .map(|c| c.installed)
        });
        if let Some(v) = cached {
            v
        } else {
            let v = apps
                .call_method1("is_installed", ("django.contrib.staticfiles",))?
                .is_truthy()?;
            if let Ok(mut g) = INSTALLED.lock() {
                *g = Some(InstalledCache {
                    configs: configs.unbind(),
                    len,
                    installed: v,
                });
            }
            v
        }
    };
    if !installed {
        return python();
    }
    // `from django.contrib.staticfiles.storage import staticfiles_storage`
    // (the module global, read live), then the LazyObject's `_wrapped`.
    let Some(lazy) = b.sf_module.bind(py).get_item("staticfiles_storage")? else {
        return python();
    };
    let storage = lazy
        .getattr(pyo3::intern!(py, "__dict__"))
        .ok()
        .and_then(|d| d.get_item("_wrapped").ok());
    let key = storage.as_ref().and_then(|s| {
        if !s.get_type().is(b.sf_storage_cls.bind(py)) {
            return None;
        }
        if !s.get_type().getattr("url").ok()?.is(b.fs_url.bind(py)) {
            return None;
        }
        let d = s.getattr(pyo3::intern!(py, "__dict__")).ok()?;
        if d.contains("url").ok()? {
            return None;
        }
        let base = d.get_item("base_url").ok()?;
        let base = base.cast_exact::<PyString>().ok()?.to_str().ok()?.to_owned();
        Some((base, path_str.to_str().ok()?.to_owned()))
    });
    if let Some(key) = &key {
        if let Ok(g) = MEMO.lock() {
            if let Some(v) = g.as_ref().and_then(|m| m.map.get(key)) {
                return Ok(v.bind(py).clone());
            }
        }
    }
    let url = lazy.call_method1(pyo3::intern!(py, "url"), (path,))?;
    if let Some(key) = key {
        if let Ok(mut g) = MEMO.lock() {
            let m = g.get_or_insert_with(|| StaticUrlMemo { map: HashMap::new() });
            if m.map.len() >= STATIC_URL_MEMO_CAP {
                m.map.clear();
            }
            m.map.insert(key, url.clone().unbind());
        }
    }
    Ok(url)
}

/// `StaticNode.render`.
pub(crate) fn static_tag(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::Static { path, varname, token } = p else {
        return Ok(());
    };
    let res = (|| -> PyResult<()> {
        let py = rctx.py();
        let path = expr_res(rctx, path)?;
        let url = static_handle_simple(py, &path)?;
        let ae = rctx.autoescape()?;
        match varname {
            None if ae => out.push_str(&value::conditional_escape_str(&url)?),
            None => out.push_str(&py_str_of(&url)?),
            Some(name) => {
                let v = if ae {
                    helpers(py)?.conditional_escape.bind(py).call1((url,))?
                } else {
                    url
                };
                rctx.set_item(name, &v)?;
            }
        }
        Ok(())
    })();
    res.inspect_err(|e| annotate(rctx, e, token))
}
