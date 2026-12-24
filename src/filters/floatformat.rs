//! Native `floatformat` (port of `defaultfilters.floatformat` +
//! `formats.number_format` + `numberformat.format`).
//!
//! The value is taken through its exact decimal digit string (`str(int)`,
//! `repr(float)` via `str`, `str(Decimal)` or the input `str`), so
//! `Decimal(str(text))` is reproduced digit-for-digit: `as_tuple()`'s
//! coefficient/exponent, the 200-digit cutoff, `int(d) - d` and
//! `quantize(exp, ROUND_HALF_UP)` are all integer digit-string operations.
//! Localization stays native too: `get_language()` / `get_format()` are
//! the live-cache helpers shared with `{{ value }}` rendering, and the
//! separator/grouping layout is a straight port of `numberformat.format`.
//!
//! Anything outside the proven grammar (non-ASCII / whitespace /
//! underscore strings, NaN/Infinity, exponents beyond the cutoff, exotic
//! args, non-`str` separators, lazy inputs, subclasses) calls the real
//! Python filter, which raises / returns exactly what stock does.

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyFloat, PyInt, PyList, PyString, PyTuple, PyType};

use crate::render::context::Rctx;
use crate::render::value::{helpers, mark_safe_str};

struct Ff {
    py_floatformat: Py<PyAny>,
    decimal: Py<PyType>,
}

fn ff(py: Python<'_>) -> PyResult<&Ff> {
    static FF: PyOnceLock<Ff> = PyOnceLock::new();
    FF.get_or_try_init(py, || -> PyResult<Ff> {
        Ok(Ff {
            py_floatformat: py
                .import("django.template.defaultfilters")?
                .getattr("floatformat")?
                .unbind(),
            decimal: py
                .import("decimal")?
                .getattr("Decimal")?
                .cast_into::<PyType>()?
                .unbind(),
        })
    })
}

/// A finite `Decimal` as `as_tuple()` reports it: sign, coefficient digits
/// (ASCII, no leading zeros, never empty, max 200 digits) and exponent.
/// Stored inline on the stack (zero heap allocation).
struct Dec {
    neg: bool,
    coef: [u8; 201],
    coef_len: usize,
    exp: i64,
}

impl Dec {
    #[inline]
    fn digits(&self) -> &[u8] {
        &self.coef[..self.coef_len]
    }
}

/// Strict `Decimal(str)` grammar: `[+-]? (digits [. digits?] | . digits)
/// ([eE] [+-]? digits)?`, ASCII only, no whitespace/underscores. Exponents
/// are bounded (the 200 cutoff returns long before they matter); `None`
/// sends the call to Python.
fn parse_decimal(s: &str) -> Option<Dec> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut neg = false;
    if let Some(&c) = b.first() {
        if c == b'+' || c == b'-' {
            neg = c == b'-';
            i = 1;
        }
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = &b[int_start..i];
    let mut frac_digits: &[u8] = &[];
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let fs = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = &b[fs..i];
    }
    if int_digits.is_empty() && frac_digits.is_empty() {
        return None;
    }
    let mut e: i64 = 0;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        let mut eneg = false;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            eneg = b[i] == b'-';
            i += 1;
        }
        let es = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == es || i - es > 6 {
            return None;
        }
        e = s[es..i].parse().ok()?;
        if eneg {
            e = -e;
        }
    }
    if i != b.len() {
        return None;
    }
    let exp = e - i64::try_from(frac_digits.len()).ok()?;
    if exp.abs() > 200 {
        return None;
    }
    // Strip leading zeros without allocating.
    let mut coef = [0u8; 201];
    let mut coef_len = 0usize;
    let mut seen_nonzero = false;
    for &c in int_digits.iter().chain(frac_digits.iter()) {
        if !seen_nonzero && c == b'0' {
            continue;
        }
        seen_nonzero = true;
        if coef_len >= 200 {
            return None;
        }
        coef[coef_len] = c;
        coef_len += 1;
    }
    if coef_len == 0 {
        coef[0] = b'0';
        coef_len = 1;
    }
    Some(Dec {
        neg,
        coef,
        coef_len,
        exp,
    })
}

/// Parsed filter arg: `(p, force_grouping, use_l10n)`; `None` → Python.
fn parse_arg(args: &[Bound<'_, PyAny>]) -> Option<(i64, bool, bool)> {
    let Some(arg) = args.first() else {
        return Some((-1, false, true));
    };
    if let Ok(i) = arg.cast_exact::<PyInt>() {
        let p: i64 = i.extract().ok()?;
        return (p.abs() <= 1000).then_some((p, false, true));
    }
    // exact `str` or `SafeString` (string literals arrive mark_safe'd)
    let s = arg.cast::<PyString>().ok()?;
    let ty = arg.get_type();
    if !(arg.is_exact_instance_of::<PyString>()
        || ty.is(helpers(arg.py()).ok()?.safe_string.bind(arg.py())))
    {
        return None;
    }
    let s = s.to_str().ok()?;
    if s.is_empty() {
        return None; // `arg[-1]` IndexError
    }
    let (rest, grouping, l10n) = if s.ends_with("gu") || s.ends_with("ug") {
        (&s[..s.len() - 2], true, false)
    } else if let Some(r) = s.strip_suffix('g') {
        (r, true, true)
    } else if let Some(r) = s.strip_suffix('u') {
        (r, false, false)
    } else {
        (s, false, true)
    };
    if rest.is_empty() {
        return Some((-1, grouping, l10n));
    }
    let digits = rest.strip_prefix(['+', '-']).unwrap_or(rest);
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut p: i64 = digits.parse().ok()?;
    if rest.starts_with('-') {
        p = -p;
    }
    Some((p, grouping, l10n))
}

/// Non-negative `i64` → `usize` (all values here are bounded by the
/// 200-digit cutoff or the 4-digit precision limit).
fn to_usize(v: i64) -> usize {
    usize::try_from(v).unwrap_or(0)
}

fn len_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Stack-backed ASCII byte buffer (256 bytes inline, heap fallback for
/// very large precisions up to 1000).
enum SmallBytes {
    Inline { buf: [u8; 256], len: usize },
    Heap(Vec<u8>),
}

impl SmallBytes {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        // SAFETY: only ASCII bytes are ever written into SmallBytes.
        std::str::from_utf8(self.as_slice()).unwrap_or_default()
    }

    #[inline]
    fn with_capacity(cap: usize) -> Self {
        if cap <= 256 {
            Self::Inline {
                buf: [0u8; 256],
                len: 0,
            }
        } else {
            Self::Heap(Vec::with_capacity(cap))
        }
    }

    #[inline]
    fn push(&mut self, b: u8) {
        match self {
            Self::Inline { buf, len } if *len < 256 => {
                buf[*len] = b;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(*len + 16);
                v.extend_from_slice(&buf[..*len]);
                v.push(b);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(b),
        }
    }

    #[inline]
    fn extend_from_slice(&mut self, s: &[u8]) {
        match self {
            Self::Inline { buf, len } if *len + s.len() <= 256 => {
                buf[*len..*len + s.len()].copy_from_slice(s);
                *len += s.len();
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(*len + s.len());
                v.extend_from_slice(&buf[..*len]);
                v.extend_from_slice(s);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.extend_from_slice(s),
        }
    }

    #[inline]
    fn push_zeros(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        match self {
            Self::Inline { buf, len } if *len + count <= 256 => {
                buf[*len..*len + count].fill(b'0');
                *len += count;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(*len + count);
                v.extend_from_slice(&buf[..*len]);
                v.resize(*len + count, b'0');
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.resize(v.len() + count, b'0'),
        }
    }
}

/// Format an `i64` into a stack buffer and return the valid UTF-8 slice.
#[inline]
fn fmt_i64_buf(mut n: i64, buf: &mut [u8; 24]) -> &str {
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    // Unused mut warning suppressor not needed if we don't mutate n:
    let _ = &mut n;
    std::str::from_utf8(&buf[i..]).unwrap_or_default()
}

/// `"%d" % int(d)` into a stack-backed buffer.
fn int_bytes(dec: &Dec) -> SmallBytes {
    let cd = dec.digits();
    let len = len_i64(cd.len());
    if dec.exp >= 0 {
        if cd == b"0" {
            let mut b = SmallBytes::with_capacity(1);
            b.push(b'0');
            b
        } else {
            let extra = to_usize(dec.exp);
            let mut b = SmallBytes::with_capacity(cd.len() + extra + 1);
            if dec.neg {
                b.push(b'-');
            }
            b.extend_from_slice(cd);
            b.push_zeros(extra);
            b
        }
    } else if len + dec.exp > 0 {
        let take = to_usize(len + dec.exp);
        let mut b = SmallBytes::with_capacity(take + 1);
        if dec.neg {
            b.push(b'-');
        }
        b.extend_from_slice(&cd[..take]);
        b
    } else {
        let mut b = SmallBytes::with_capacity(1);
        b.push(b'0');
        b
    }
}

/// `int(d) - d == 0`.
fn fraction_is_zero(dec: &Dec) -> bool {
    if dec.exp >= 0 {
        return true;
    }
    let cd = dec.digits();
    let frac_len = to_usize(-dec.exp);
    let len = cd.len();
    if frac_len >= len {
        return cd == b"0";
    }
    cd[len - frac_len..].iter().all(|&c| c == b'0')
}

/// Coefficient of `abs(d).quantize(Decimal(1).scaleb(-places), ROUND_HALF_UP)`.
fn quantize_coef(dec: &Dec, places: usize) -> SmallBytes {
    let cd = dec.digits();
    let target = -len_i64(places);
    if dec.exp >= target {
        if cd == b"0" {
            let mut b = SmallBytes::with_capacity(1);
            b.push(b'0');
            return b;
        }
        let extra = to_usize(dec.exp - target);
        let mut digits = SmallBytes::with_capacity(cd.len() + extra);
        digits.extend_from_slice(cd);
        digits.push_zeros(extra);
        return digits;
    }
    let dropped = to_usize(target - dec.exp);
    let len = cd.len();
    // `len <= 200`, so `kept_len <= 201 <= 256`: always fits inline on stack.
    let mut buf = [0u8; 256];
    let (mut kept_len, first_dropped) = match dropped.cmp(&len) {
        std::cmp::Ordering::Greater => {
            buf[0] = b'0';
            (1usize, b'0')
        }
        std::cmp::Ordering::Equal => {
            buf[0] = b'0';
            (1usize, cd[0])
        }
        std::cmp::Ordering::Less => {
            let k = len - dropped;
            buf[..k].copy_from_slice(&cd[..k]);
            (k, cd[k])
        }
    };
    if first_dropped >= b'5' {
        let mut pos = kept_len;
        loop {
            if pos == 0 {
                buf.copy_within(0..kept_len, 1);
                buf[0] = b'1';
                kept_len += 1;
                break;
            }
            pos -= 1;
            if buf[pos] == b'9' {
                buf[pos] = b'0';
            } else {
                buf[pos] += 1;
                break;
            }
        }
    }
    SmallBytes::Inline { buf, len: kept_len }
}

/// The `number` string stock builds from `rounded_d.as_tuple()`.
fn rounded_bytes(dec: &Dec, places: usize) -> SmallBytes {
    let coef_buf = quantize_coef(dec, places);
    let coef = coef_buf.as_slice();
    let pad = (places + 1).saturating_sub(coef.len());
    let total = pad + coef.len();
    let split = total - places;
    let mut s = SmallBytes::with_capacity(total + 2);
    if dec.neg && coef != b"0" {
        s.push(b'-');
    }
    if pad >= split {
        s.push_zeros(split);
        s.push(b'.');
        s.push_zeros(pad - split);
        s.extend_from_slice(coef);
    } else {
        let coef_int = split - pad;
        s.push_zeros(pad);
        s.extend_from_slice(&coef[..coef_int]);
        s.push(b'.');
        s.extend_from_slice(&coef[coef_int..]);
    }
    s
}

enum Grouping {
    None,
    Uniform(usize),
    Custom(Vec<i64>),
}

/// `numberformat.format` grouping intervals; `None` for shapes the port
/// does not model (→ Python).
fn parse_grouping(grouping: &Bound<'_, PyAny>) -> Option<Grouping> {
    if let Ok(i) = grouping.cast_exact::<PyInt>() {
        let g: i64 = i.extract().ok()?;
        if g == 0 {
            return Some(Grouping::None);
        }
        if g > 0 {
            return Some(Grouping::Uniform(usize::try_from(g).ok()?));
        }
        return Some(Grouping::Custom(vec![g, 0]));
    }
    let items: Vec<Bound<'_, PyAny>> = if let Ok(t) = grouping.cast_exact::<PyTuple>() {
        t.iter().collect()
    } else if let Ok(l) = grouping.cast_exact::<PyList>() {
        l.iter().collect()
    } else {
        return None;
    };
    let mut v = Vec::with_capacity(items.len());
    for it in items {
        v.push(it.cast_exact::<PyInt>().ok()?.extract::<i64>().ok()?);
    }
    if v.is_empty() {
        return None; // `intervals.pop(0)` IndexError
    }
    if v.len() == 2 && v[1] == 0 && v[0] > 0 {
        return Some(Grouping::Uniform(usize::try_from(v[0]).ok()?));
    }
    Some(Grouping::Custom(v))
}

fn exact_str<'a>(v: &'a Bound<'_, PyAny>) -> Option<&'a str> {
    v.cast_exact::<PyString>().ok()?.to_str().ok()
}

fn write_formatted_number(
    number: &str,
    decimal_pos: usize,
    decimal_sep: &str,
    grouping: Option<(&crate::render::context::CachedGrouping, &str)>,
    out: &mut String,
) {
    use crate::render::context::CachedGrouping;
    let (sign, body) = match number.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", number),
    };
    let (int_part, dec_slice) = match body.split_once('.') {
        Some((i, d)) => (i, &d[..d.len().min(decimal_pos)]),
        None => (body, ""),
    };
    out.push_str(sign);
    match grouping {
        None => out.push_str(int_part),
        Some((CachedGrouping::Uniform(group), thousand_sep)) if int_part.is_ascii() => {
            let group = *group;
            let n = int_part.len();
            if n <= group {
                out.push_str(int_part);
            } else {
                let first = if n % group == 0 { group } else { n % group };
                out.push_str(&int_part[..first]);
                let mut pos = first;
                while pos < n {
                    out.push_str(thousand_sep);
                    out.push_str(&int_part[pos..pos + group]);
                    pos += group;
                }
            }
        }
        Some((CachedGrouping::Uniform(group), thousand_sep)) => {
            let mut iv = vec![i64::try_from(*group).unwrap_or(3), 0];
            let rev_sep: String = thousand_sep.chars().rev().collect();
            let mut active = iv.remove(0);
            let mut gd = String::with_capacity(int_part.len() * 2);
            let mut cnt: i64 = 0;
            for digit in int_part.chars().rev() {
                if cnt != 0 && cnt == active {
                    if !iv.is_empty() {
                        let nxt = iv.remove(0);
                        if nxt != 0 {
                            active = nxt;
                        }
                    }
                    gd.push_str(&rev_sep);
                    cnt = 0;
                }
                gd.push(digit);
                cnt += 1;
            }
            out.extend(gd.chars().rev());
        }
        Some((CachedGrouping::Custom(iv_ref), thousand_sep)) => {
            let mut iv = iv_ref.clone();
            let rev_sep: String = thousand_sep.chars().rev().collect();
            let mut active = iv.remove(0);
            let mut gd = String::with_capacity(int_part.len() * 2);
            let mut cnt: i64 = 0;
            for digit in int_part.chars().rev() {
                if cnt != 0 && cnt == active {
                    if !iv.is_empty() {
                        let nxt = iv.remove(0);
                        if nxt != 0 {
                            active = nxt;
                        }
                    }
                    gd.push_str(&rev_sep);
                    cnt = 0;
                }
                gd.push(digit);
                cnt += 1;
            }
            out.extend(gd.chars().rev());
        }
    }
    if decimal_pos > 0 {
        out.push_str(decimal_sep);
        out.push_str(dec_slice);
        let pad = decimal_pos - dec_slice.len();
        if pad > 0 {
            out.extend(std::iter::repeat_n('0', pad));
        }
    }
}

/// `formats.number_format(number, decimal_pos, use_l10n, force_grouping)`
/// appending directly into `out`; returns `Ok(false)` → Python fallback.
pub(super) fn number_format_into(
    rc: &mut Rctx<'_>,
    number: &str,
    decimal_pos: usize,
    use_l10n: bool,
    force_grouping: bool,
    out: &mut String,
) -> PyResult<bool> {
    let want_grouping = (use_l10n && !rc.int_str_is_plain()?) || force_grouping;
    if use_l10n {
        return Ok(rc
            .env_with_num_fmt_l10n(want_grouping, |decimal_sep, grouping| {
                write_formatted_number(number, decimal_pos, decimal_sep, grouping, out);
            })?
            .is_some());
    }
    let py = rc.py();
    let sep_obj = super::get_format(py, "DECIMAL_SEPARATOR", None, false)?;
    let Some(decimal_sep) = exact_str(&sep_obj) else {
        return Ok(false);
    };
    let ts_obj: Bound<'_, PyAny>;
    let mut grouping: Option<(crate::render::context::CachedGrouping, &str)> = None;
    if want_grouping {
        let g = super::get_format(py, "NUMBER_GROUPING", None, false)?;
        let Some(parsed) = parse_grouping(&g) else {
            return Ok(false);
        };
        ts_obj = super::get_format(py, "THOUSAND_SEPARATOR", None, false)?;
        match parsed {
            Grouping::None => {}
            Grouping::Uniform(u) => {
                let Some(ts) = exact_str(&ts_obj) else {
                    return Ok(false);
                };
                grouping = Some((crate::render::context::CachedGrouping::Uniform(u), ts));
            }
            Grouping::Custom(v) => {
                let Some(ts) = exact_str(&ts_obj) else {
                    return Ok(false);
                };
                grouping = Some((crate::render::context::CachedGrouping::Custom(v), ts));
            }
        }
    }
    let g_ref = grouping.as_ref().map(|(cg, ts)| (cg, *ts));
    write_formatted_number(number, decimal_pos, decimal_sep, g_ref, out);
    Ok(true)
}

/// `formats.number_format(number, decimal_pos, use_l10n, force_grouping)`
/// for a `str` number; `None` → Python.
pub(super) fn number_format(
    rc: &mut Rctx<'_>,
    number: &str,
    decimal_pos: usize,
    use_l10n: bool,
    force_grouping: bool,
) -> PyResult<Option<String>> {
    let mut out = String::with_capacity(number.len() + 16);
    if number_format_into(rc, number, decimal_pos, use_l10n, force_grouping, &mut out)? {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}

fn fast<'py>(
    rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = rc.py();
    let Some((p, force_grouping, use_l10n)) = parse_arg(args) else {
        return Ok(None);
    };
    let mut i64_buf = [0u8; 24];
    let owned_str: Bound<'py, PyString>;
    let mut input_val: Option<Bound<'py, PyAny>> = None;
    let text: &str = if input.is_exact_instance_of::<PyString>()
        || std::ptr::eq(crate::render::value::type_ptr(input), rc.safe_string_ptr)
    {
        let Ok(s) = input.cast::<PyString>()?.to_str() else {
            return Ok(None);
        };
        if s.is_empty() {
            return Ok(Some(PyString::new(py, "").into_any()));
        }
        input_val = Some(input.clone());
        s
    } else if input.is_exact_instance_of::<PyInt>() {
        if let Ok(n) = input.extract::<i64>() {
            fmt_i64_buf(n, &mut i64_buf)
        } else {
            owned_str = input.str()?;
            let Ok(t) = owned_str.to_str() else {
                return Ok(None);
            };
            input_val = Some(owned_str.clone().into_any());
            t
        }
    } else if input.is_exact_instance_of::<PyFloat>()
        || std::ptr::eq(
            crate::render::value::type_ptr(input),
            ff(py)?.decimal.as_ptr().cast(),
        )
    {
        owned_str = input.str()?;
        let Ok(t) = owned_str.to_str() else {
            return Ok(None);
        };
        input_val = Some(owned_str.clone().into_any());
        t
    } else {
        return Ok(None);
    };
    let Some(d) = parse_decimal(text) else {
        return Ok(None);
    };
    if len_i64(d.coef_len) + d.exp.abs() > 200 {
        return Ok(Some(match input_val {
            Some(v) => v,
            None => input.str()?.into_any(),
        }));
    }
    let frac_zero = fraction_is_zero(&d);
    let out = if frac_zero && p <= 0 {
        let nb = int_bytes(&d);
        number_format(rc, nb.as_str(), 0, use_l10n, force_grouping)?
    } else {
        let places = to_usize(p.abs());
        let nb = rounded_bytes(&d, places);
        number_format(rc, nb.as_str(), places, use_l10n, force_grouping)?
    };
    match out {
        Some(s) => Ok(Some(mark_safe_str(py, &s)?)),
        None => Ok(None),
    }
}

/// Terminal-render fast path for `{{ x|floatformat:... }}`: appends the
/// formatted number directly into `out` (always `mark_safe` in Django)
/// without allocating a Python `PyString` or `SafeString`.
pub(crate) fn floatformat_into<'py>(
    rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
    _escape: bool,
    out: &mut String,
) -> PyResult<bool> {
    let py = rc.py();
    let Some((p, force_grouping, use_l10n)) = parse_arg(args) else {
        return Ok(false);
    };
    let mut i64_buf = [0u8; 24];
    let owned_str: Bound<'py, PyString>;
    let text: &str = if input.is_exact_instance_of::<PyString>()
        || std::ptr::eq(crate::render::value::type_ptr(input), rc.safe_string_ptr)
    {
        let Ok(s) = input.cast::<PyString>()?.to_str() else {
            return Ok(false);
        };
        if s.is_empty() {
            return Ok(true);
        }
        s
    } else if input.is_exact_instance_of::<PyInt>() {
        if let Ok(n) = input.extract::<i64>() {
            fmt_i64_buf(n, &mut i64_buf)
        } else {
            owned_str = input.str()?;
            let Ok(t) = owned_str.to_str() else {
                return Ok(false);
            };
            t
        }
    } else if input.is_exact_instance_of::<PyFloat>()
        || std::ptr::eq(
            crate::render::value::type_ptr(input),
            ff(py)?.decimal.as_ptr().cast(),
        )
    {
        owned_str = input.str()?;
        let Ok(t) = owned_str.to_str() else {
            return Ok(false);
        };
        t
    } else {
        return Ok(false);
    };
    let Some(d) = parse_decimal(text) else {
        return Ok(false);
    };
    if len_i64(d.coef_len) + d.exp.abs() > 200 {
        return Ok(false);
    }
    let frac_zero = fraction_is_zero(&d);
    if frac_zero && p <= 0 {
        let nb = int_bytes(&d);
        number_format_into(rc, nb.as_str(), 0, use_l10n, force_grouping, out)
    } else {
        let places = to_usize(p.abs());
        let nb = rounded_bytes(&d, places);
        number_format_into(rc, nb.as_str(), places, use_l10n, force_grouping, out)
    }
}

/// `floatformat(text, arg=-1)`.
pub(crate) fn floatformat<'py>(
    rc: &mut Rctx<'py>,
    input: &Bound<'py, PyAny>,
    args: &[Bound<'py, PyAny>],
    _ae: Option<bool>,
) -> PyResult<Bound<'py, PyAny>> {
    if let Some(v) = fast(rc, input, args)? {
        return Ok(v);
    }
    let py = rc.py();
    let mut a: Vec<Bound<'py, PyAny>> = Vec::with_capacity(1 + args.len());
    a.push(input.clone());
    a.extend(args.iter().cloned());
    ff(py)?.py_floatformat.bind(py).call1(PyTuple::new(py, a)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(s: &str, p: i64) -> String {
        let d = parse_decimal(s).unwrap();
        if fraction_is_zero(&d) && p <= 0 {
            int_bytes(&d).as_str().to_string()
        } else {
            rounded_bytes(&d, to_usize(p.abs())).as_str().to_string()
        }
    }

    #[test]
    fn rounding() {
        assert_eq!(num("34.23234", -1), "34.2");
        assert_eq!(num("34.00000", -1), "34");
        assert_eq!(num("34.26000", -1), "34.3");
        assert_eq!(num("0.5", 0), "1.");
        assert_eq!(num("-0.001", 2), "0.00");
        assert_eq!(num("9.995", 2), "10.00");
        assert_eq!(num("1E+5", 2), "100000.00");
        assert_eq!(num("-1.5", 0), "-2.");
        assert_eq!(num("0.0005", 3), "0.001");
    }
}
