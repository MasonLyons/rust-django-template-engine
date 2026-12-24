//! String filters of `django.template.defaultfilters` (native ports).

use pyo3::prelude::*;
use pyo3::types::{PySlice, PyString};

use crate::render::context::Rctx;
use crate::render::value::{helpers, is_safe_data, mark_safe_bound};

use std::cell::RefCell;

use unicode_normalization::UnicodeNormalization;

use super::{is_err, trans_state, utils, TransState};

pub(super) fn int_of<'py>(py: Python<'py>, v: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    if v.is_exact_instance_of::<pyo3::types::PyInt>() {
        return Ok(v.clone());
    }
    helpers(py)?.int_builtin.bind(py).call1((v,))
}

/// `addslashes`: `value.replace("\\", "\\\\").replace('"', '\\"').replace("'", "\\'")`
pub(crate) fn addslashes<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let s = input.str()?;
    s.call_method1("replace", ("\\", "\\\\"))?
        .call_method1("replace", ("\"", "\\\""))?
        .call_method1("replace", ("'", "\\'"))
}

/// Terminal-render fast path for `{{ x|capfirst }}`.
pub(crate) fn capfirst_into<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    // Exact `int` (not bool): `str(int)` starts with a digit or '-', so
    // `capfirst` is the identity and has no HTML specials.
    if let Ok(i) = input.cast_exact::<pyo3::types::PyInt>() {
        if let Ok(n) = i.extract::<i64>() {
            crate::nodes::push_i64(out, n);
            return Ok(true);
        }
    }
    let s = input.str()?;
    let Ok(st) = s.to_str() else {
        return Ok(false);
    };
    if st.is_empty() {
        return Ok(true);
    }
    let b = st.as_bytes()[0];
    if b < 128 {
        if !b.is_ascii_lowercase() {
            if escape {
                crate::render::value::escape_html_into(st, out);
            } else {
                out.push_str(st);
            }
            return Ok(true);
        }
        out.push(b.to_ascii_uppercase() as char);
        if escape {
            crate::render::value::escape_html_into(&st[1..], out);
        } else {
            out.push_str(&st[1..]);
        }
        return Ok(true);
    }
    Ok(false)
}

/// Terminal-render fast path for `{{ x|upper }}` (ASCII fast path).
pub(crate) fn upper_into<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    let s = input.str()?;
    if s.is_exact_instance_of::<PyString>() {
        if let Ok(st) = s.to_str() {
            if st.is_ascii() {
                if !st.bytes().any(|b| b.is_ascii_lowercase()) {
                    if escape {
                        crate::render::value::escape_html_into(st, out);
                    } else {
                        out.push_str(st);
                    }
                    return Ok(true);
                }
                let up = st.to_ascii_uppercase();
                if escape {
                    crate::render::value::escape_html_into(&up, out);
                } else {
                    out.push_str(&up);
                }
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Terminal-render fast path for `{{ x|lower }}` (ASCII fast path).
pub(crate) fn lower_into<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    let s = input.str()?;
    if s.is_exact_instance_of::<PyString>() {
        if let Ok(st) = s.to_str() {
            if st.is_ascii() {
                if !st.bytes().any(|b| b.is_ascii_uppercase()) {
                    if escape {
                        crate::render::value::escape_html_into(st, out);
                    } else {
                        out.push_str(st);
                    }
                    return Ok(true);
                }
                let lo = st.to_ascii_lowercase();
                if escape {
                    crate::render::value::escape_html_into(&lo, out);
                } else {
                    out.push_str(&lo);
                }
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Terminal-render fast path for `{{ x|truncatewords:N }}`.
pub(crate) fn truncatewords_into<'py>(
    rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    let py = input.py();
    let is_plain = input.is_exact_instance_of::<PyString>()
        || std::ptr::eq(input.get_type().as_ptr().cast(), rc.safe_string_ptr);
    if !is_plain {
        return Ok(false);
    }
    let length = match int_of(py, &args[0]) {
        Ok(v) => v,
        Err(e) if is_err::<pyo3::exceptions::PyValueError>(py, &e) => return Ok(false),
        Err(e) => return Err(e),
    };
    let Ok(length_i) = length.extract::<i64>() else {
        return Ok(false);
    };
    if length_i <= 0 {
        return Ok(true);
    }
    let Ok(raw) = input.cast::<PyString>()?.to_str() else {
        return Ok(false);
    };
    let limit = usize::try_from(length_i).unwrap_or(usize::MAX);
    let mut words = raw
        .split(crate::tags::simple::py_ws)
        .filter(|w| !w.is_empty());
    let mut buf = String::with_capacity(raw.len().min(256));
    let mut count = 0usize;
    let mut truncated = false;
    while let Some(w) = words.next() {
        if count == limit {
            truncated = true;
            break;
        }
        if count > 0 {
            buf.push(' ');
        }
        buf.push_str(w);
        count += 1;
    }
    if truncated {
        let final_s = add_truncation_text(&buf, " …");
        if escape {
            crate::render::value::escape_html_into(&final_s, out);
        } else {
            out.push_str(&final_s);
        }
    } else if escape {
        crate::render::value::escape_html_into(&buf, out);
    } else {
        out.push_str(&buf);
    }
    Ok(true)
}

/// Terminal-render fast path for `{{ x|truncatechars:N }}`.
pub(crate) fn truncatechars_into<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    let py = input.py();
    if !input.is_exact_instance_of::<PyString>() {
        return Ok(false);
    }
    let length = match int_of(py, &args[0]) {
        Ok(v) => v,
        Err(e) if is_err::<pyo3::exceptions::PyValueError>(py, &e) => return Ok(false),
        Err(e) => return Err(e),
    };
    let Ok(length_i) = length.extract::<i64>() else {
        return Ok(false);
    };
    if length_i <= 0 {
        return Ok(true);
    }
    let Ok(raw) = input.cast::<PyString>()?.to_str() else {
        return Ok(false);
    };
    let push_s = |s: &str, out: &mut String| {
        if escape {
            crate::render::value::escape_html_into(s, out);
        } else {
            out.push_str(s);
        }
    };
    // ASCII fast path: already NFC, 1 byte == 1 non-combining char.
    if raw.is_ascii() {
        let limit = usize::try_from(length_i).unwrap_or(usize::MAX);
        if raw.len() <= limit {
            push_s(raw, out);
            return Ok(true);
        }
        let Some((ellipsis, width)) = translated_ellipsis(py)? else {
            return Ok(false);
        };
        let cut_len = usize::try_from((length_i - width).max(0)).unwrap_or(0).min(raw.len());
        let res = add_truncation_text(&raw[..cut_len], &ellipsis);
        push_s(&res, out);
        return Ok(true);
    }
    let normed;
    let text = if unicode_normalization::is_nfc_quick(raw.chars())
        == unicode_normalization::IsNormalized::Yes
    {
        raw
    } else {
        normed = raw.nfc().collect::<String>();
        normed.as_str()
    };
    let mut count: i64 = 0;
    let mut truncates = false;
    for c in text.chars() {
        if unicode_normalization::char::canonical_combining_class(c) != 0 {
            continue;
        }
        count += 1;
        if count > length_i {
            truncates = true;
            break;
        }
    }
    if !truncates {
        push_s(text, out);
        return Ok(true);
    }
    let Some((ellipsis, width)) = translated_ellipsis(py)? else {
        return Ok(false);
    };
    let truncate_len = (length_i - width).max(0);
    let mut s_len: i64 = 0;
    let mut end_index: Option<usize> = None;
    for (i, c) in text.char_indices() {
        if unicode_normalization::char::canonical_combining_class(c) != 0 {
            continue;
        }
        s_len += 1;
        if end_index.is_none() && s_len > truncate_len {
            end_index = Some(i);
        }
        if s_len > length_i {
            let cut = text.get(..end_index.unwrap_or(0)).unwrap_or("");
            let res = add_truncation_text(cut, &ellipsis);
            push_s(&res, out);
            return Ok(true);
        }
    }
    push_s(text, out);
    Ok(true)
}

/// Terminal-render fast path for `{{ x|striptags }}`.
pub(crate) fn striptags_into<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    let s = input.str()?;
    let Ok(text) = s.to_str() else {
        return Ok(false);
    };
    match strip_simple(text) {
        Strip::Unchanged => {
            if escape {
                crate::render::value::escape_html_into(text, out);
            } else {
                out.push_str(text);
            }
            Ok(true)
        }
        Strip::Done(res) => {
            if escape {
                crate::render::value::escape_html_into(&res, out);
            } else {
                out.push_str(&res);
            }
            Ok(true)
        }
        Strip::Fallback => Ok(false),
    }
}

/// `capfirst`: `value and value[0].upper() + value[1:]`
pub(crate) fn capfirst<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    if s.len()? == 0 {
        return Ok(s.into_any());
    }
    // ASCII first char: Python `str.upper()` on a single ASCII char is
    // exactly `to_ascii_uppercase`, so build the whole result natively.
    // (Surrogate strings: `to_str` fails → stock path below.)
    if let Ok(st) = s.to_str() {
        let b = st.as_bytes()[0];
        if b < 128 {
            if !b.is_ascii_lowercase() {
                return Ok(s.into_any());
            }
            let mut out = String::with_capacity(st.len());
            out.push(b.to_ascii_uppercase() as char);
            out.push_str(&st[1..]);
            return Ok(PyString::new(py, &out).into_any());
        }
    }
    let first = s.get_item(0)?.call_method0("upper")?;
    let rest = s.get_item(PySlice::new(py, 1, isize::MAX, 1))?;
    first.add(&rest)
}

/// `center`: 6.1 `f"{value:^{int(arg)}}"` (with width ≤ 0 short-circuit),
/// 5.2 `value.center(int(arg))` — `str.center` is byte-identical to `^`
/// formatting (extra pad on the LEFT), so one call covers both branches.
pub(crate) fn center<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let width = int_of(py, &args[0])?;
    if utils(py)?.center_via_format {
        if width.le(0_i64)? {
            return Ok(s.into_any());
        }
        let spec = PyString::new(py, &format!("^{width}"));
        py.eval(c"format", None, None)?.call((&s, spec), None)
    } else {
        s.call_method1("center", (width,))
    }
}

/// `cut` (`register.filter` no flags → outer generic mark inert):
/// `safe = isinstance(value, SafeData); value = value.replace(arg, "");`
/// `if safe and arg != ";": return mark_safe(value); return value`
pub(crate) fn cut<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let s = input.str()?;
    let safe = is_safe_data(&s)?;
    let v = s.call_method1("replace", (&args[0], ""))?;
    if safe && !args[0].eq(";")? {
        return mark_safe_bound(&v);
    }
    Ok(v)
}

/// `stringformat`: `("%" + str(arg)) % value`, `ValueError`/`TypeError` → `""`.
pub(crate) fn stringformat<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let py_e: PyResult<Bound<'py, PyAny>> = (|| {
        let value = if input.is_instance_of::<pyo3::types::PyTuple>() {
            input.str()?.into_any()
        } else {
            input.clone()
        };
        let spec = PyString::new(py, &format!("%{}", args[0].str()?));
        spec.call_method1("__mod__", (value,))
    })();
    match py_e {
        Ok(v) => Ok(v),
        Err(e)
            if is_err::<pyo3::exceptions::PyValueError>(py, &e)
                || is_err::<pyo3::exceptions::PyTypeError>(py, &e) =>
        {
            Ok(PyString::new(py, "").into_any())
        }
        Err(e) => Err(e),
    }
}

/// `slugify`: `_slugify(value)`.
pub(crate) fn slugify<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    utils(py)?.slugify.bind(py).call1((s,))
}

/// `title`: `re.sub("([a-z])'([A-Z])", lower, re.sub(r"\d([A-Z])", lower, value.title()))`
pub(crate) fn title<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    use regex::Captures;
    let py = input.py();
    let u = utils(py)?;
    let t = input.str()?.call_method0("title")?;
    let t = t.to_string();
    let o1 = u
        .title_lower_re
        .replace_all(&t, |c: &Captures| c[0].to_lowercase());
    let o2 = u
        .title_digit_re
        .replace_all(&o1, |c: &Captures| c[0].to_lowercase());
    Ok(PyString::new(py, &o2).into_any())
}

/// Stock `add_truncation_text(text, truncate)` for an already-resolved
/// `truncate` string.
pub(super) fn add_truncation_text(text: &str, truncate: &str) -> String {
    const KEY: &str = "%(truncated_text)s";
    if let Some(pos) = truncate.find(KEY) {
        // `truncate % {"truncated_text": text}`: the named key is
        // substituted, a stray `%` elsewhere raises in Python — our
        // translations never contain one, but callers only pass the
        // resolved pgettext result (the filter never passes a custom
        // truncate string), so native replace is exact.
        let mut out = String::with_capacity(text.len() + truncate.len());
        out.push_str(&truncate[..pos]);
        out.push_str(text);
        out.push_str(&truncate[pos + KEY.len()..]);
        return out;
    }
    if text.ends_with(truncate) {
        return text.to_string();
    }
    format!("{text}{truncate}")
}

/// Translated ellipsis `pgettext("String to return when truncating text",
/// "%(truncated_text)s…")`, cached per `(language, USE_I18N)` snapshot; a
/// `None` snapshot (settings lookup failed — stock raises there too) never
/// hits the cache.
struct TruncCache {
    /// Translated ellipsis format plus the non-combining width of
    /// `add_truncation_text("", format)` (placeholder substituted with the
    /// empty text), per `calculate_truncate_chars_length`.
    ellipsis: Option<(String, i64)>,
    state: Option<TransState>,
}

thread_local! {
    static TRUNC: RefCell<TruncCache> = const {
        RefCell::new(TruncCache { ellipsis: None, state: None })
    };
}

/// `True` while `django.utils.text`'s `pgettext` global (which
/// `add_truncation_text` resolves at call time) is the stock function.
fn text_pgettext_stock(py: Python<'_>) -> PyResult<bool> {
    static G: pyo3::sync::PyOnceLock<Py<pyo3::types::PyDict>> = pyo3::sync::PyOnceLock::new();
    let globals = G
        .get_or_try_init(py, || -> PyResult<_> {
            Ok(py.import("django.utils.text")?.dict().unbind())
        })?
        .bind(py);
    let stock = utils(py)?.pgettext.bind(py);
    Ok(globals.get_item("pgettext")?.is_some_and(|g| g.is(stock)))
}

pub(super) fn translated_ellipsis(py: Python<'_>) -> PyResult<Option<(String, i64)>> {
    if !text_pgettext_stock(py)? {
        return Ok(None);
    }
    let state = trans_state(py);
    let hit = TRUNC.with(|c| {
        let c = c.borrow();
        match (&c.ellipsis, c.state.as_ref()) {
            (Some(s), Some(prev)) if Some(prev) == state.as_ref() => Some(s.clone()),
            _ => None,
        }
    });
    if let Some(v) = hit {
        return Ok(Some(v));
    }
    let format = utils(py)?
        .pgettext
        .bind(py)
        .call1(("String to return when truncating text", "%(truncated_text)s…"))?
        .extract::<String>()?;
    let width = add_truncation_text("", &format)
        .chars()
        .filter(|c| unicode_normalization::char::canonical_combining_class(*c) == 0)
        .count();
    let v = (format, i64::try_from(width).unwrap_or(i64::MAX));
    TRUNC.with(|c| {
        let mut c = c.borrow_mut();
        c.ellipsis = Some(v.clone());
        c.state = state;
    });
    Ok(Some(v))
}

fn trunc_python<'py>(
    py: Python<'py>,
    s: &Bound<'py, PyString>,
    length: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let trunc = utils(py)?.truncator.bind(py).call1((s,))?;
    trunc.call_method1("chars", (length,))
}

/// Port of `Truncator.chars(length)` + `_text_chars` (html=False). Exact-
/// `str` inputs with valid UTF-8 only; everything else keeps the Python
/// `Truncator`. The translated ellipsis (and its cache-state probe) is only
/// resolved when truncation actually fires: pass 1 just counts
/// non-combining chars, pass 2 recomputes the cut offset with the width.
pub(crate) fn truncatechars<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let length = match int_of(py, &args[0]) {
        Ok(v) => v,
        Err(e) if is_err::<pyo3::exceptions::PyValueError>(py, &e) => return Ok(s.into_any()),
        Err(e) => return Err(e),
    };
    let Ok(length_i) = length.extract::<i64>() else {
        // Huge ints still work in Python; keep the stock path.
        return trunc_python(py, &s, &length);
    };
    if length_i <= 0 {
        return Ok(PyString::new(py, "").into_any());
    }
    // Non-exact strings keep the Python `Truncator` (stock `Truncator.__init__`
    // runs `str(text)` again and attribute shadowing stays stock).
    if !input.is_exact_instance_of::<PyString>() {
        return trunc_python(py, &s, &length);
    }
    let Ok(raw) = s.to_str() else {
        return trunc_python(py, &s, &length);
    };
    let normed;
    let text = if unicode_normalization::is_nfc_quick(raw.chars())
        == unicode_normalization::IsNormalized::Yes
    {
        raw
    } else {
        normed = raw.nfc().collect::<String>();
        normed.as_str()
    };
    // Pass 1: does it truncate at all (non-combining count > length)?
    let mut count: i64 = 0;
    let mut truncates = false;
    for c in text.chars() {
        if unicode_normalization::char::canonical_combining_class(c) != 0 {
            continue;
        }
        count += 1;
        if count > length_i {
            truncates = true;
            break;
        }
    }
    if !truncates {
        return Ok(PyString::new(py, text).into_any());
    }
    // Pass 2: resolve the ellipsis and locate the cut offset (stock never
    // cuts mid combining sequence).
    let Some((ellipsis, width)) = translated_ellipsis(py)? else {
        return trunc_python(py, &s, &length);
    };
    let truncate_len = (length_i - width).max(0);
    let mut s_len: i64 = 0;
    let mut end_index: Option<usize> = None;
    for (i, c) in text.char_indices() {
        if unicode_normalization::char::canonical_combining_class(c) != 0 {
            continue;
        }
        s_len += 1;
        if end_index.is_none() && s_len > truncate_len {
            end_index = Some(i);
        }
        if s_len > length_i {
            let cut = text.get(..end_index.unwrap_or(0)).unwrap_or("");
            let out = add_truncation_text(cut, &ellipsis);
            return Ok(PyString::new(py, &out).into_any());
        }
    }
    // Defensive: pass 1 proved truncation, so the loop always returns.
    Ok(PyString::new(py, text).into_any())
}

/// `truncatewords`: `Truncator(value).words(length, truncate=" …")`.
/// Native port of `Truncator._text_words` for exact `str` / `SafeString`
/// inputs with valid UTF-8; anything else keeps the stock Python `Truncator`.
pub(crate) fn truncatewords<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let length = match int_of(py, &args[0]) {
        Ok(v) => v,
        Err(e) if is_err::<pyo3::exceptions::PyValueError>(py, &e) => return Ok(s.into_any()),
        Err(e) => return Err(e),
    };
    if let Ok(length_i) = length.extract::<i64>() {
        if length_i <= 0 {
            return Ok(PyString::new(py, "").into_any());
        }
        let is_plain = input.is_exact_instance_of::<PyString>()
            || input.get_type().is(helpers(py)?.safe_string.bind(py));
        if is_plain {
            if let Ok(raw) = s.to_str() {
                let limit = usize::try_from(length_i).unwrap_or(usize::MAX);
                let mut words = raw
                    .split(crate::tags::simple::py_ws)
                    .filter(|w| !w.is_empty());
                let mut out = String::with_capacity(raw.len().min(256));
                let mut count = 0usize;
                let mut truncated = false;
                while let Some(w) = words.next() {
                    if count == limit {
                        truncated = true;
                        break;
                    }
                    if count > 0 {
                        out.push(' ');
                    }
                    out.push_str(w);
                    count += 1;
                }
                if truncated {
                    let final_s = add_truncation_text(&out, " …");
                    return Ok(PyString::new(py, &final_s).into_any());
                }
                return Ok(PyString::new(py, &out).into_any());
            }
        }
    }
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("truncate", " …")?;
    let trunc = utils(py)?.truncator.bind(py).call1((s,))?;
    trunc.call_method("words", (length,), Some(&kwargs))
}

/// `upper`: `value.upper()`.
pub(crate) fn upper<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    if s.is_exact_instance_of::<PyString>() {
        if let Ok(st) = s.to_str() {
            if st.is_ascii() {
                if !st.bytes().any(|b| b.is_ascii_lowercase()) {
                    return Ok(s.into_any());
                }
                return Ok(PyString::new(py, &st.to_ascii_uppercase()).into_any());
            }
        }
    }
    s.call_method0(pyo3::intern!(py, "upper"))
}

/// `lower`: `value.lower()`.
pub(crate) fn lower<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    if s.is_exact_instance_of::<PyString>() {
        if let Ok(st) = s.to_str() {
            if st.is_ascii() {
                if !st.bytes().any(|b| b.is_ascii_uppercase()) {
                    return Ok(s.into_any());
                }
                return Ok(PyString::new(py, &st.to_ascii_lowercase()).into_any());
            }
        }
    }
    s.call_method0(pyo3::intern!(py, "lower"))
}

/// `wordcount`: `len(value.split())`.
pub(crate) fn wordcount<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let words = input.str()?.call_method0("split")?;
    let n: i64 = words.len()?.try_into()?;
    Ok(n.into_pyobject(input.py())?.into_any())
}

/// `wordwrap`: `wrap(value, int(arg))`.
pub(crate) fn wordwrap<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let width = int_of(py, &args[0])?;
    utils(py)?.wrap.bind(py).call1((s, width))
}

/// `ljust`: `value.ljust(int(arg))`.
pub(crate) fn ljust<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let w = int_of(py, &args[0])?;
    s.call_method1("ljust", (w,))
}

/// `rjust`: `value.rjust(int(arg))`.
pub(crate) fn rjust<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let w = int_of(py, &args[0])?;
    s.call_method1("rjust", (w,))
}

/// `striptags`: `strip_tags(value)`.
///
/// Native only for "simple" HTML, where every `HTMLParser` version Django
/// supports emits exactly the text between tags: plain start/end tags with
/// ordinary attributes, and `&name;` / `&#N;` / `&#xH;` references (kept
/// verbatim, as `MLStripper` re-emits them). Anything else (comments,
/// declarations, raw-text elements, a stray `<`, a bare `&`) takes the stock
/// Python `strip_tags`.
pub(crate) fn striptags<'py>(
    _rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    _args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = input.py();
    let s = input.str()?;
    let stripped = match s.to_str() {
        Ok(text) => strip_simple(text),
        Err(_) => Strip::Fallback,
    };
    match stripped {
        Strip::Unchanged => Ok(s.into_any()),
        Strip::Done(out) => Ok(PyString::new(py, &out).into_any()),
        Strip::Fallback => utils(py)?.strip_tags.bind(py).call1((s,)),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Strip {
    /// Stock's loop never runs (`"<" not in value or ">" not in value`).
    Unchanged,
    Done(String),
    Fallback,
}

/// Elements `HTMLParser` switches into raw-text / escapable-raw-text mode
/// for (the set grew across 3.13/3.14 patch releases): their content is not
/// plain data, so keep the Python path.
const RAW_TEXT_ELEMENTS: [&str; 10] = [
    "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "noscript",
    "plaintext",
];

fn is_ws(ch: u8) -> bool {
    matches!(ch, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn strip_simple(text: &str) -> Strip {
    if !(text.contains('<') && text.contains('>')) {
        return Strip::Unchanged;
    }
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut last = 0;
    while let Some(off) = memchr::memchr2(b'<', b'&', &b[i..]) {
        let p = i + off;
        if b[p] == b'&' {
            match entity_end(b, p) {
                // References are re-emitted verbatim: copy as text.
                Some(e) => i = e,
                None => return Strip::Fallback,
            }
            continue;
        }
        let Some(e) = tag_end(b, p) else {
            return Strip::Fallback;
        };
        out.push_str(&text[last..p]);
        i = e;
        last = e;
    }
    out.push_str(&text[last..]);
    Strip::Done(out)
}

/// End of `&name;`, `&#digits;` or `&#xhex;` starting at `p`.
pub(super) fn entity_end(b: &[u8], p: usize) -> Option<usize> {
    let mut j = p + 1;
    if b.get(j) == Some(&b'#') {
        j += 1;
        let hex = matches!(b.get(j), Some(b'x' | b'X'));
        if hex {
            j += 1;
        }
        let start = j;
        while b
            .get(j)
            .is_some_and(|c| if hex { c.is_ascii_hexdigit() } else { c.is_ascii_digit() })
        {
            j += 1;
        }
        if j == start {
            return None;
        }
    } else {
        if !b.get(j).is_some_and(u8::is_ascii_alphabetic) {
            return None;
        }
        while b.get(j).is_some_and(u8::is_ascii_alphanumeric) {
            j += 1;
        }
    }
    (b.get(j) == Some(&b';')).then_some(j + 1)
}

/// End (index after `>`) of a simple start or end tag at `start`
/// (`bytes[start] == '<'`).
pub(super) fn tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let at = |i: usize| bytes.get(i).copied();
    let mut pos = start + 1;
    let end_tag = at(pos) == Some(b'/');
    if end_tag {
        pos += 1;
    }
    let name_start = pos;
    if !at(pos).is_some_and(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    while at(pos).is_some_and(|ch| ch.is_ascii_alphanumeric()) {
        pos += 1;
    }
    let name = &bytes[name_start..pos];
    if RAW_TEXT_ELEMENTS.iter().any(|r| r.as_bytes().eq_ignore_ascii_case(name)) {
        return None;
    }
    if end_tag {
        return (at(pos) == Some(b'>')).then_some(pos + 1);
    }
    loop {
        let ws_start = pos;
        while at(pos).is_some_and(is_ws) {
            pos += 1;
        }
        match at(pos)? {
            b'>' => return Some(pos + 1),
            b'/' => return (at(pos + 1) == Some(b'>')).then_some(pos + 2),
            _ => {}
        }
        // An attribute must be separated from the name/previous attribute.
        if pos == ws_start {
            return None;
        }
        let first = at(pos)?;
        if !(first.is_ascii_alphabetic() || first == b'_' || first == b':') {
            return None;
        }
        while at(pos)
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b':' | b'.'))
        {
            pos += 1;
        }
        let mut value = pos;
        while at(value).is_some_and(is_ws) {
            value += 1;
        }
        if at(value) != Some(b'=') {
            continue;
        }
        value += 1;
        while at(value).is_some_and(is_ws) {
            value += 1;
        }
        if let quote @ (b'"' | b'\'') = at(value)? {
            value += 1;
            while at(value)? != quote {
                if matches!(bytes[value], b'<' | b'>') {
                    return None;
                }
                value += 1;
            }
            value += 1;
        } else {
            let unquoted = value;
            while at(value).is_some_and(|ch| {
                !is_ws(ch) && !matches!(ch, b'"' | b'\'' | b'<' | b'>' | b'=' | b'`' | b'/')
            }) {
                value += 1;
            }
            if value == unquoted {
                return None;
            }
        }
        pos = value;
    }
}

#[cfg(test)]
mod strip_tests {
    use super::{strip_simple, Strip};

    fn done(s: &str) -> Strip {
        Strip::Done(s.to_string())
    }

    #[test]
    fn simple() {
        assert_eq!(strip_simple("<p>Hello <b>world</b></p>"), done("Hello world"));
        assert_eq!(strip_simple("a &amp; b<br/>c<br />d"), done("a &amp; bcd"));
        assert_eq!(
            strip_simple(r#"<a href="/x?a=1&amp;b=2" class='c' data-x=y disabled>t</a>"#),
            done("t")
        );
        assert_eq!(strip_simple("&#39;<i>x</i>&#x27;"), done("&#39;x&#x27;"));
        assert_eq!(strip_simple("no tags"), Strip::Unchanged);
        assert_eq!(strip_simple("a < b"), Strip::Unchanged);
        assert_eq!(strip_simple("<p"), Strip::Unchanged);
    }

    #[test]
    fn fallbacks() {
        for s in [
            "a < b > c",
            "<!-- c --><p>x</p>",
            "<script>x</script>",
            "<TITLE>x</TITLE>",
            "AT&T <b>x</b>",
            "<p>&amp</p>",
            "<a title=\"a>b\">x</a>",
            "</p >",
            "<p/ >",
            "<a href=/x/>y</a>",
            "<p>x</p><",
            "<!DOCTYPE html><p>x</p>",
            "<?xml?><p>x</p>",
            "<a b=>x</a>",
            "<a\u{a0}b>x</a>",
        ] {
            assert_eq!(strip_simple(s), Strip::Fallback, "{s}");
        }
    }
}
