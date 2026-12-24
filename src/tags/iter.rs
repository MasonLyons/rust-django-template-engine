//! `ForNode` / `IfNode` / `WithNode` render ports.

use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PyString, PyTuple};

use super::{annotate, expr_res_ign, with_scoped, Expr, TagPayload};
use crate::nodes::{self, NodeList};
use crate::render::context::{ForState, Rctx};
use crate::render::value;
/// `ForNode.render`.
pub(crate) fn for_tag(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::For {
        loopvars,
        loopkeys,
        seq,
        rev,
        body,
        empty,
        with_length,
        forloop_free,
        forloop_used,
        token,
        ..
    } = p
    else {
        return Ok(());
    };
    let start = out.len();
    let res = do_for(
        rctx, loopvars, loopkeys, seq, *rev, body, empty, *with_length, *forloop_free, *forloop_used,
        out,
    );
    if let Err(e) = &res {
        out.truncate(start);
        annotate(rctx, e, token);
    }
    res
}

/// Bind one iteration's loop variable(s) and render `body` into `out`.
#[allow(clippy::too_many_arguments)]
fn run_for_iter<'py>(
    rctx: &mut Rctx<'py>,
    item: &Bound<'py, PyAny>,
    i: usize,
    len_i64: i64,
    len_values: usize,
    slot: usize,
    loop_dict: Option<&Bound<'py, PyDict>>,
    forloop_used: u16,
    unpack: bool,
    num_loopvars: usize,
    loopkeys: &[Py<PyString>],
    body: &NodeList,
    out: &mut String,
) -> PyResult<()> {
    let py = rctx.py();
    rctx.forstack[slot].i = i64::try_from(i).unwrap_or(i64::MAX);
    if let Some(ld) = loop_dict {
        fl_update(py, ld, forloop_used, i, len_i64, len_values)?;
    }
    let mut pop_context = false;
    if unpack {
        // len(item), TypeError -> 1 (stock).
        let len_item = match values_len(item) {
            Ok(n) => n,
            Err(e) if e.is_instance_of::<pyo3::exceptions::PyTypeError>(py) => 1,
            Err(e) => return Err(e),
        };
        if num_loopvars != len_item {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "Need {num_loopvars} values to unpack in for loop; got {len_item}. "
            )));
        }
        let d = PyDict::new(py);
        for (name, val) in loopkeys.iter().zip(item.try_iter()?) {
            d.set_item(name.bind(py), val?)?;
        }
        let d = d.into_any();
        if !rctx.push_layer(Some(&d))? {
            rctx.push(d)?;
            rctx.invalidate()?;
        }
        pop_context = true;
    } else {
        rctx.set_item_key(loopkeys[0].bind(py), item)?;
    }
    let r = nodes::render_list(rctx, body, out);
    if pop_context && !rctx.pop_layer()? {
        let p = rctx.pop();
        rctx.invalidate()?;
        p?;
    }
    r
}

/// Set up `forloop` dict and push the native slot on `rctx.forstack`.
fn init_forloop<'py>(
    rctx: &mut Rctx<'py>,
    len_values: usize,
    with_length: bool,
    forloop_free: bool,
) -> PyResult<(Option<Bound<'py, PyDict>>, i64, usize)> {
    let py = rctx.py();
    let len_i64 = i64::try_from(len_values).unwrap_or(i64::MAX);
    let k_forloop = intern!(py, "forloop");
    let loop_dict = if forloop_free {
        None
    } else {
        let parentloop = match rctx.get_item_key(k_forloop)? {
            Some(p) => p,
            None => PyDict::new(py).into_any(),
        };
        let d = PyDict::new(py);
        d.set_item(intern!(py, "parentloop"), &parentloop)?;
        if with_length {
            d.set_item(intern!(py, "length"), PyInt::new(py, len_i64))?;
        }
        rctx.set_item_key(k_forloop, &d)?;
        Some(d)
    };
    rctx.forstack.push(ForState { i: 0, len: len_i64 });
    let slot = rctx.forstack.len() - 1;
    Ok((loop_dict, len_i64, slot))
}

#[allow(clippy::too_many_arguments)]
fn do_for(
    rctx: &mut Rctx<'_>,
    loopvars: &[String],
    loopkeys: &[Py<PyString>],
    seq: &Expr,
    rev: bool,
    body: &NodeList,
    empty: &NodeList,
    with_length: bool,
    forloop_free: bool,
    forloop_used: u16,
    out: &mut String,
) -> PyResult<()> {
    let py = rctx.py();
    with_scoped(rctx, &None, |rctx| {
        let mut values = expr_res_ign(rctx, seq, true)?;
        if values.is_none() {
            return nodes::render_list(rctx, empty, out);
        }
        let num_loopvars = loopvars.len();
        let unpack = num_loopvars > 1;

        // Exact list fast path: no `hasattr("__len__")`, no Vec collection.
        if let Ok(list) = values.cast_exact::<PyList>() {
            let len_values = list.len();
            if len_values < 1 {
                return nodes::render_list(rctx, empty, out);
            }
            let (loop_dict, len_i64, slot) =
                init_forloop(rctx, len_values, with_length, forloop_free)?;
            let mut res = Ok(());
            if rev {
                let mut i = 0usize;
                for idx in (0..len_values).rev() {
                    if idx >= list.len() {
                        continue;
                    }
                    let item = match list.get_item(idx) {
                        Ok(it) => it,
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    };
                    if let Err(e) = run_for_iter(
                        rctx, &item, i, len_i64, len_values, slot, loop_dict.as_ref(),
                        forloop_used, unpack, num_loopvars, loopkeys, body, out,
                    ) {
                        res = Err(e);
                        break;
                    }
                    i += 1;
                }
            } else {
                let mut i = 0usize;
                loop {
                    if i >= list.len() {
                        break;
                    }
                    let item = match list.get_item(i) {
                        Ok(it) => it,
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    };
                    if let Err(e) = run_for_iter(
                        rctx, &item, i, len_i64, len_values, slot, loop_dict.as_ref(),
                        forloop_used, unpack, num_loopvars, loopkeys, body, out,
                    ) {
                        res = Err(e);
                        break;
                    }
                    i += 1;
                }
            }
            rctx.forstack.pop();
            return res;
        }

        // Exact tuple fast path: immutable, no `hasattr("__len__")`, no Vec.
        if let Ok(tup) = values.cast_exact::<PyTuple>() {
            let len_values = tup.len();
            if len_values < 1 {
                return nodes::render_list(rctx, empty, out);
            }
            let (loop_dict, len_i64, slot) =
                init_forloop(rctx, len_values, with_length, forloop_free)?;
            let mut res = Ok(());
            for i in 0..len_values {
                let idx = if rev { len_values - 1 - i } else { i };
                let item = match tup.get_item(idx) {
                    Ok(it) => it,
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                };
                if let Err(e) = run_for_iter(
                    rctx, &item, i, len_i64, len_values, slot, loop_dict.as_ref(),
                    forloop_used, unpack, num_loopvars, loopkeys, body, out,
                ) {
                    res = Err(e);
                    break;
                }
            }
            rctx.forstack.pop();
            return res;
        }

        // Generic path: `if not hasattr(values, "__len__"): values = list(values)`
        if !values.hasattr(intern!(py, "__len__"))? {
            let items: Vec<Bound<'_, PyAny>> = values.try_iter()?.collect::<PyResult<_>>()?;
            values = PyList::new(py, items)?.into_any();
        }
        let mut items: Vec<Bound<'_, PyAny>> = values.try_iter()?.collect::<PyResult<_>>()?;
        let len_values = items.len();
        if len_values < 1 {
            return nodes::render_list(rctx, empty, out);
        }
        if rev {
            items.reverse();
        }
        let (loop_dict, len_i64, slot) =
            init_forloop(rctx, len_values, with_length, forloop_free)?;
        let mut res = Ok(());
        for (i, item) in items.iter().enumerate() {
            if let Err(e) = run_for_iter(
                rctx, item, i, len_i64, len_values, slot, loop_dict.as_ref(),
                forloop_used, unpack, num_loopvars, loopkeys, body, out,
            ) {
                res = Err(e);
                break;
            }
        }
        rctx.forstack.pop();
        res
    })
}

/// Per-iteration `forloop` dict updates for the keys the parse-time scan
/// proved the body reads (`forloop_used` mask).
fn fl_update(
    py: Python<'_>,
    loop_dict: &Bound<'_, PyDict>,
    mask: u16,
    i: usize,
    len_i64: i64,
    len_values: usize,
) -> PyResult<()> {
    let i64v = i64::try_from(i).unwrap_or(i64::MAX);
    if mask & super::FL_COUNTER0 != 0 {
        loop_dict.set_item(intern!(py, "counter0"), PyInt::new(py, i64v))?;
    }
    if mask & super::FL_COUNTER != 0 {
        loop_dict.set_item(intern!(py, "counter"), PyInt::new(py, i64v + 1))?;
    }
    if mask & super::FL_REVCOUNTER != 0 {
        loop_dict.set_item(intern!(py, "revcounter"), PyInt::new(py, len_i64 - i64v))?;
    }
    if mask & super::FL_REVCOUNTER0 != 0 {
        loop_dict.set_item(intern!(py, "revcounter0"), PyInt::new(py, len_i64 - i64v - 1))?;
    }
    if mask & super::FL_FIRST != 0 {
        loop_dict.set_item(intern!(py, "first"), PyBool::new(py, i == 0))?;
    }
    if mask & super::FL_LAST != 0 {
        loop_dict.set_item(intern!(py, "last"), PyBool::new(py, i == len_values - 1))?;
    }
    Ok(())
}

fn values_len(v: &Bound<'_, PyAny>) -> PyResult<usize> {
    v.len()
}

/// `IfNode.render`: first matching arm renders; VDX inside a condition is
// not possible (ifexpr.eval already folds try/except → False).
#[inline(never)]
pub(crate) fn if_tag(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::If { arms, token } = p else {
        return Ok(());
    };
    // Render straight into `out`; on error roll it back so no partial arm
    // output leaks (stock renders the arm into its own buffer).
    let start = out.len();
    for (cond, nodelist) in arms {
        let matched = match cond {
            Some(c) => match c.test(rctx) {
                Ok(v) => v,
                Err(e) if value::is_var_does_not_exist(rctx.py(), &e) => false,
                Err(e) => return if_err(rctx, e, token),
            },
            None => true,
        };
        if matched {
            return match nodes::render_list(rctx, nodelist, out) {
                Ok(()) => Ok(()),
                Err(e) => {
                    out.truncate(start);
                    if_err(rctx, e, token)
                }
            };
        }
    }
    Ok(())
}

#[cold]
fn if_err(rctx: &Rctx<'_>, e: PyErr, token: &crate::lexer::Token) -> PyResult<()> {
    annotate(rctx, &e, token);
    Err(e)
}

/// `WithNode.render`.
pub(crate) fn with_tag(rctx: &mut Rctx<'_>, p: &TagPayload, out: &mut String) -> PyResult<()> {
    let TagPayload::With {
        values,
        keys,
        body,
        token,
    } = p
    else {
        return Ok(());
    };
    let start = out.len();
    let res = (|| -> PyResult<()> {
        let py = rctx.py();
        let d = PyDict::new(py);
        for (k, (_, v)) in keys.iter().zip(values.iter()) {
            d.set_item(k.bind(py), expr_res_ign(rctx, v, false)?)?;
        }
        with_scoped(rctx, &Some(d.into_any()), |rctx| {
            nodes::render_list(rctx, body, out)
        })
    })();
    if let Err(e) = &res {
        out.truncate(start);
        annotate(rctx, e, token);
    }
    res
}
