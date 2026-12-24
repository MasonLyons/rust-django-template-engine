# django-rust-templates

[![CI](https://github.com/MasonLyons/rust-django-template-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/MasonLyons/rust-django-template-engine/actions/workflows/ci.yml)
[![License: BSD-3-Clause](https://img.shields.io/badge/license-BSD--3--Clause-blue.svg)](LICENSE)

A drop-in replacement for Django's template engine, written in Rust.

It re-implements the Django template language natively: the lexer, parser,
node tree, renderer, and the built-in tags and filters. It produces
**byte-identical output** to stock Django and passes **100% of Django's own
template test suite** on Django 5.2 and 6.1. On the benchmark below it renders
**~30× faster** and compiles templates **~12× faster** than stock Django
(and **~9.5× faster** than Jinja2).

```python
TEMPLATES = [
    {
        "BACKEND": "django_rust_templates.RustTemplates",  # was django.template.backends.django.DjangoTemplates
        "DIRS": [BASE_DIR / "templates"],
        "APP_DIRS": True,
        "OPTIONS": {"context_processors": [...]},  # same options as DjangoTemplates
    },
]
```

> **Status:** early (0.4.13). Correctness is gated on Django's own test suite,
> but the project hasn't had wide production use yet.

## Contents

- [Installation](#installation)
- [Usage](#usage)
- [Compatibility](#compatibility)
- [Performance](#performance)
- [Testing](#testing)
- [How it works](#how-it-works)
- [Development](#development)
- [License](#license)

## Installation

```bash
pip install django-rust-templates
```

Prebuilt wheels are published for CPython 3.12, 3.13 and 3.14 on Linux
x86_64 and aarch64 (manylinux glibc ≥ 2.28 and musllinux). It requires
Django ≥ 5.2.

### Building from source

On other platforms pip falls back to the source distribution, or you can build
from git. Either way you need a Rust toolchain ([rustup](https://rustup.rs);
the pinned version in `rust-toolchain.toml` is installed automatically) and
Python ≥ 3.12.

```bash
pip install git+https://github.com/MasonLyons/rust-django-template-engine.git
```

Or from a checkout:

```bash
git clone https://github.com/MasonLyons/rust-django-template-engine.git
cd rust-django-template-engine
pip install .
```

## Usage

### As a Django backend

Swap the `BACKEND` in `TEMPLATES` (see above). `RustTemplates` accepts the
same `DIRS`, `APP_DIRS` and `OPTIONS` as `DjangoTemplates`: `context_processors`,
`debug`, `loaders`, `string_if_invalid`, `file_charset`, `libraries`,
`builtins` and `autoescape`. `render()`, `render_to_string()`, template
loaders, `{% load %}` and your custom tag libraries work unchanged.

### Forms

Django renders forms and widgets (`{{ form }}`, `{{ field }}`,
`form.as_div`) through `FORM_RENDERER`, whose default builds its own
*stock* template engine, so form HTML doesn't touch `TEMPLATES` at all.
To render it natively too:

```python
FORM_RENDERER = "django_rust_templates.forms.RustFormRenderer"
```

It loads the same built-in form templates as Django's default
`DjangoTemplates` renderer (and each app's `templates` directory), so
output is identical. Rendering an 8-field form is about 2.6× faster;
the rest of the time is Django's own form and widget code.

### Standalone

`Engine` mirrors `django.template.Engine` (Django settings must be
configured, as with the stock engine):

```python
from django.template import Context
from django_rust_templates import Engine

engine = Engine(dirs=["templates"], libraries={"mytags": "myapp.templatetags.mytags"})
template = engine.from_string("Hello {{ user.name|title }}!")
template.render(Context({"user": {"name": "ada lovelace"}}))  # 'Hello Ada Lovelace!'
```

## Compatibility

| | Supported |
|---|---|
| Django | 5.2 LTS, 6.1 |
| Python | 3.12, 3.13, 3.14 |
| Platforms | Linux x86_64 and aarch64 (e.g. AWS Graviton), tested in CI; anything Rust and PyO3 target should build |

- **Output parity.** Rendered output, error types and error messages
  (including line numbers and the Django 6.1 `Template: name,` prefix) match
  stock Django exactly. Any difference is a bug, so please
  [open an issue](https://github.com/MasonLyons/rust-django-template-engine/issues).
- **Built-in tags and filters** run natively, including `extends`/`block`,
  `include`, `for`, `if`, `with`, `cycle`, `url`, `csrf_token`, Django 6.1
  `partialdef`/`partial`, `{% translate "literal" %}`, `{% blocktranslate %}`,
  `{% static %}`, and filters such as `date`, `floatformat`, `urlize`, `join`,
  `striptags`, `truncatechars_html`/`truncatewords_html` and `filesizeformat`,
  plus humanize's `naturaltime` and, on integers, `intcomma`, `intword` and
  `ordinal`.
- **Custom and third-party tag libraries** keep working. `simple_tag` and
  `inclusion_tag` run on native helper nodes. Other tags (custom compile
  functions, `simple_block_tag`) are
  bridged to their Python implementation, so their own code runs at Python
  speed while the rest of the template stays native. When a bridged *block*
  tag (e.g. `{% localtime %}`, `{% cache %}`, `simple_block_tag`) calls
  `parser.parse()`, its body compiles on the Rust parser and renders
  natively.
- **The Python node API** (`template.nodelist`, `get_nodes_by_type`,
  `render_annotated`) is exposed through stock-compatible adapter nodes, so
  tooling that inspects compiled templates keeps working.

## Performance

Microseconds per operation; lower is better. **×** is the speedup over
stock Django.

| scenario | render stock | render rust | render × | compile stock | compile rust | compile × |
|---|---:|---:|---:|---:|---:|---:|
| simple_var | 13.1 µs | 2.4 µs | **5.38×** | 23.5 µs | 1.6 µs | **14.28×** |
| filter_chain | 69.1 µs | 4.1 µs | **16.95×** | 154.6 µs | 4.3 µs | **35.59×** |
| many_vars | 165.8 µs | 6.3 µs | **26.33×** | 557.3 µs | 32.0 µs | **17.40×** |
| loop | 4211.9 µs | 45.2 µs | **93.29×** | 103.8 µs | 5.3 µs | **19.54×** |
| if_branch | 1744.3 µs | 54.4 µs | **32.04×** | 119.3 µs | 6.9 µs | **17.33×** |
| attr_lookup | 2057.2 µs | 67.2 µs | **30.61×** | 172.2 µs | 8.3 µs | **20.72×** |
| autoescape | 768.8 µs | 41.0 µs | **18.76×** | 71.4 µs | 4.0 µs | **17.69×** |
| cycle_reset | 757.1 µs | 34.2 µs | **22.14×** | 128.2 µs | 6.5 µs | **19.86×** |
| firstof_widthratio | 37.4 µs | 2.6 µs | **14.31×** | 98.0 µs | 5.4 µs | **18.04×** |
| date_filter | 2539.1 µs | 24.4 µs | **103.87×** | 95.9 µs | 4.0 µs | **24.11×** |
| url_tag | 47.7 µs | 3.7 µs | **12.95×** | 41.6 µs | 2.5 µs | **16.35×** |
| include | 3484.5 µs | 113.4 µs | **30.72×** | 71.6 µs | 10.0 µs | **7.18×** |
| extends | 1357.2 µs | 33.7 µs | **40.28×** | 120.3 µs | 13.3 µs | **9.03×** |
| nested_table | 3048.6 µs | 48.6 µs | **62.72×** | 124.6 µs | 8.2 µs | **15.16×** |
| with_if_scopes | 89.0 µs | 5.2 µs | **16.99×** | 738.8 µs | 40.7 µs | **18.16×** |
| spaceless_table | 23.4 µs | 1.9 µs | **12.14×** | 13.0 µs | 1.6 µs | **7.91×** |
| bridged_simple_tag | 290.0 µs | 21.0 µs | **13.81×** | 76.4 µs | 18.3 µs | **4.18×** |
| cached_extends | 213.8 µs | 20.9 µs | **10.21×** | 1.3 µs | 0.4 µs | **3.71×** |
| value_types | 3931.2 µs | 111.2 µs | **35.35×** | 55.8 µs | 3.0 µs | **18.89×** |
| csrf_token_loop | 342.1 µs | 9.7 µs | **35.18×** | 45.2 µs | 3.1 µs | **14.40×** |
| inclusion_tag | 1266.9 µs | 59.3 µs | **21.36×** | 79.6 µs | 15.9 µs | **5.00×** |
| include_with | 3942.7 µs | 109.2 µs | **36.12×** | 106.1 µs | 15.6 µs | **6.81×** |
| index_none_lookup | 11723.5 µs | 119.2 µs | **98.36×** | 105.6 µs | 8.2 µs | **12.86×** |
| object_attrs | 2595.6 µs | 62.5 µs | **41.51×** | 80.7 µs | 6.0 µs | **13.40×** |
| object_methods | 1435.6 µs | 100.7 µs | **14.26×** | 68.3 µs | 5.0 µs | **13.64×** |
| object_properties | 2792.5 µs | 101.0 µs | **27.65×** | 102.9 µs | 7.1 µs | **14.48×** |
| realistic_page | 20877.0 µs | 806.0 µs | **25.90×** | 1.3 µs | 0.3 µs | **4.03×** |
| floatformat | 12098.4 µs | 263.3 µs | **45.95×** | 226.0 µs | 8.8 µs | **25.74×** |
| urlize | 11142.2 µs | 212.5 µs | **52.45×** | 137.1 µs | 4.9 µs | **28.18×** |
| join | 3527.0 µs | 98.3 µs | **35.88×** | 148.0 µs | 5.5 µs | **26.82×** |
| i18n_tags | 2980.1 µs | 84.8 µs | **35.14×** | 178.2 µs | 14.9 µs | **11.93×** |
| aware_dates | 16142.4 µs | 258.3 µs | **62.50×** | 234.0 µs | 8.4 µs | **27.88×** |
| localtime_block | 15642.6 µs | 263.5 µs | **59.37×** | 250.4 µs | 51.7 µs | **4.84×** |
| simple_block_tag | 1984.8 µs | 83.0 µs | **23.92×** | 218.4 µs | 113.3 µs | **1.93×** |
| striptags_intcomma | 5174.0 µs | 81.6 µs | **63.44×** | 154.4 µs | 15.6 µs | **9.87×** |
| truncate_html_sizes | 13499.9 µs | 371.8 µs | **36.31×** | 213.4 µs | 17.7 µs | **12.03×** |
| engine_e2e | 726.3 µs | 24.5 µs | **29.65×** | 73.5 µs | 9.1 µs | **8.11×** |
| **geomean** | | | **29.65×** | | | **12.36×** |

*Linux x86_64, Python 3.13.18, Django 6.1.4, release build.*

**Methodology.** [`benchmarks/bench.py`](benchmarks/bench.py) first renders
every scenario on both engines and aborts unless the output is byte-identical,
because a speedup on wrong output is worthless. It then times each engine in
its own subprocess (so neither inherits the other's allocator or GC state),
pinned to one CPU core, and reports the minimum of 7 `timeit` repeats.
"Compile" is one template parse. In `cached_extends` and `realistic_page`
(cached loader) it is a cache-hit `get_template()`, the per-request cost in
production.

**Reading the numbers.**

- `realistic_page` is the closest to a real view: `{% extends %}` with
  `block.super`, an `{% include %}` per row, model-like objects with
  attributes, methods and properties, and the `date`, `floatformat`, `urlize`
  and `join` filters, all through the cached loader.
- The weakest rows are `simple_var` (5.4×, dominated by fixed per-render
  overhead) and `cached_extends` (10.2×, small template with inheritance).
- This measures template time only. A view's database queries and middleware
  are unaffected, so whole-request gains depend on how much of each request
  is spent rendering.
- [`benchmarks/realworld.py`](benchmarks/realworld.py) renders a full page
  through the backend with a request: context processors, `{% static %}`,
  `{% url %}`, i18n tags, messages, a form and humanize filters. Python code
  that the page calls (context processors, form and widget classes,
  translation catalog lookups, bridged tags) runs at the same speed on both
  engines, so this page is about 4.4× faster (`7326 µs` vs `1661 µs`) rather
  than 30×.

HTML escaping and the lexer's tag scanner use portable SIMD: `fearless_simd`
picks SSE2 on x86_64 and NEON on aarch64, and `memchr` picks the best
instruction set at runtime.

### Compared with Jinja2

Django also ships a Jinja2 backend, and Jinja2 is the usual choice when DTL
is too slow. [`benchmarks/jinja2_bench.py`](benchmarks/jinja2_bench.py) runs
the same scenarios through all three engines. Each scenario has a
hand-written Jinja2 template that does the same work in idiomatic Jinja2
(`loop.cycle`, `super()`, `p.full()`), and the script aborts unless all three
outputs match byte for byte. The one exception is how the entities are spelled:
markupsafe writes `&#39;` where Django writes `&#x27;`.

| scenario | render stock | render jinja2 | render rust | rust vs jinja2 |
|---|---:|---:|---:|---:|
| simple_var | 12.9 µs | 13.8 µs | 2.0 µs | **6.77×** |
| filter_chain | 66.0 µs | 52.0 µs | 3.6 µs | **14.39×** |
| many_vars | 145.8 µs | 45.0 µs | 6.2 µs | **7.28×** |
| loop | 3931.2 µs | 582.5 µs | 45.5 µs | **12.80×** |
| if_branch | 1748.9 µs | 56.0 µs | 54.6 µs | **1.03×** |
| attr_lookup | 1939.4 µs | 505.4 µs | 67.4 µs | **7.49×** |
| autoescape | 768.7 µs | 210.5 µs | 39.6 µs | **5.32×** |
| cycle_reset | 712.3 µs | 1092.4 µs | 33.8 µs | **32.34×** |
| firstof_widthratio | 32.7 µs | 20.8 µs | 2.7 µs | **7.65×** |
| date_filter | 2441.1 µs | 1855.1 µs | 25.1 µs | **73.89×** |
| url_tag | 43.8 µs | 46.1 µs | 3.6 µs | **12.77×** |
| include | 3122.5 µs | 891.3 µs | 94.6 µs | **9.42×** |
| extends | 1262.5 µs | 105.5 µs | 19.4 µs | **5.44×** |
| nested_table | 3087.6 µs | 137.9 µs | 50.7 µs | **2.72×** |
| with_if_scopes | 85.2 µs | 14.1 µs | 5.2 µs | **2.68×** |
| bridged_simple_tag | 307.2 µs | 123.1 µs | 21.7 µs | **5.67×** |
| cached_extends | 205.6 µs | 66.6 µs | 20.2 µs | **3.29×** |
| csrf_token_loop | 324.8 µs | 56.2 µs | 9.7 µs | **5.76×** |
| include_with | 3580.1 µs | 1206.0 µs | 96.7 µs | **12.47×** |
| index_none_lookup | 11810.5 µs | 239.7 µs | 118.8 µs | **2.02×** |
| object_attrs | 2525.0 µs | 247.9 µs | 62.4 µs | **3.97×** |
| object_methods | 1427.5 µs | 512.3 µs | 102.6 µs | **4.99×** |
| object_properties | 2822.0 µs | 362.9 µs | 111.0 µs | **3.27×** |
| realistic_page | 19291.7 µs | 15104.3 µs | 817.7 µs | **18.47×** |
| floatformat | 11838.9 µs | 8969.4 µs | 264.9 µs | **33.86×** |
| urlize | 11326.0 µs | 10803.9 µs | 224.7 µs | **48.09×** |
| join | 3284.5 µs | 1037.2 µs | 105.4 µs | **9.84×** |
| i18n_tags | 2657.5 µs | 2169.6 µs | 86.6 µs | **25.05×** |
| aware_dates | 16883.7 µs | 12660.2 µs | 251.4 µs | **50.37×** |
| striptags_intcomma | 5088.8 µs | 4616.3 µs | 82.5 µs | **55.96×** |
| truncate_html_sizes | 13692.6 µs | 12379.6 µs | 370.0 µs | **33.46×** |
| engine_e2e | 622.9 µs | 49.9 µs | 11.7 µs | **4.26×** |
| **geomean** | | | | **9.46×** |

*Same machine as above; Django 6.1.4, Jinja2 3.1.6 (MarkupSafe 3.0.4). Over the
same rows, Jinja2 renders 3.21× faster than stock Django and this engine
renders 30.39× faster.*

- **Compile.** Jinja2 compiles every template to Python bytecode. A fresh
  parse takes about 10× longer than stock Django and **154×** longer than
  this engine (geomean). A cache-hit `get_template()` is 2.4× faster here
  than in Jinja2.
- **Where Jinja2 keeps up.** `if_branch` (1.03×) is a loop of integer
  comparisons. Jinja2 turns `n > 90` into a Python `>` on the raw value,
  which is as fast as the native comparison here. Rows made of plain loops
  and lookups (`index_none_lookup`, `with_if_scopes`, `nested_table`) are
  2–3× faster here.
- **Where it doesn't.** Jinja2 has no `date`, `floatformat`, `urlize`,
  `intcomma` or `truncatewords_html`, and its `filesizeformat` and
  `truncate` give different output from Django's. Django projects register
  Django's own filter functions in Jinja2 (as django-jinja does), and the
  benchmark does too, so those rows run Python code at stock speed.
  Here they are native, which is why `realistic_page`, `urlize`, `date_filter`,
  `aware_dates`, `floatformat`, `striptags_intcomma` and
  `truncate_html_sizes` are 18–74× faster than Jinja2.
- **Setup.** `autoescape=True`, `ChainableUndefined` (missing lookups render
  as empty, as in DTL), `auto_reload=False`, and the i18n extension wired to
  Django's gettext. Because Jinja2 always caches compiled templates, the
  Django engines use the cached loader in every loader-based row, so the
  stock `include` and `extends` rows are not comparable with the table above.
- **Skipped.** `spaceless_table`, `inclusion_tag` and `value_types` are left
  out. Jinja2 has no `spaceless` and no inclusion tags, and it prints
  `str(value)` where DTL localizes dates and numbers.

Run the benchmarks yourself:

```bash
maturin develop --release
python benchmarks/bench.py                   # full table
python benchmarks/bench.py --only realistic  # filter scenarios
python benchmarks/realworld.py               # end-to-end page via the backend
python benchmarks/jinja2_bench.py            # stock vs Jinja2 vs Rust (pip install jinja2)
cargo bench --bench compile_bench            # Rust-only lexer micro-benchmarks
```

The CI workflow can also be run by hand (**Actions → CI → Run workflow**). It
then runs the benchmark on both x86_64 and arm64 runners and uploads the
tables as artifacts. Shared CI runners are noisy, so treat those numbers as
indicative only.

## Testing

Correctness is checked at three levels, all run in CI on both Django versions
and both CPU architectures.

1. **Django's own template test suite.** The real `template_tests` and
   `template_loader` suites from Django's repository run with the engine
   swapped in (about 5,900 renders per run). A small patch to Django's
   `runtests.py` replaces `Engine`, `Template` and the `DjangoTemplates`
   backend; see [`scripts/`](scripts/). Results: **100%** on 5.2 and 6.1.
   ```bash
   python scripts/run_django_test_suite.py --branch stable/6.1.x
   python scripts/run_django_test_suite.py --branch stable/5.2.x
   ```
   The script shallow-clones the matching Django branch into `.django-cache/`
   on first run. `scripts/known_failures-*.txt` lists accepted failures; at
   the moment it holds only one, which depends on the environment and fails
   only when run as root.
2. **Parity tests.** `pytest` renders every case through stock Django and the
   Rust engine and asserts identical output or identical errors. Cases cover
   tags, filters, escaping edge cases at SIMD block boundaries and in UTF-8,
   lexer edge cases, loaders, inheritance, partials, custom tag libraries,
   the Python nodelist API and the backend. It also includes a
   [Hypothesis](https://hypothesis.readthedocs.io) **differential fuzzer**
   that generates random nested templates and contexts.
   ```bash
   pytest
   DTL_FUZZ_ITERS=20000 pytest tests/test_fuzz.py  # longer fuzz run
   ```
3. **Rust unit tests** for the lexer, the variable/filter parser and the
   SIMD routines, checked against reference implementations:
   ```bash
   cargo test --release
   ```

### With Docker

Every service rebuilds the extension from your working tree before it runs:

```bash
make test      # pytest on Django 5.2 and 6.1
make suite     # Django's own template suite on 5.2 and 6.1
make fuzz      # long fuzz run (DTL_FUZZ_ITERS=20000 make fuzz)
make bench     # release-build benchmarks (stock Django + Jinja2)
```

## How it works

```
template source ──► lexer ──► parser ──► Rust node tree ──► renderer ──► str
   (src/lexer.rs)   (SIMD tag scan)  (src/parser.rs,      (src/render/)
                                      src/tags/, src/filters/)
```

- **Lexer** (`src/lexer.rs`): an exact port of Django's `tag_re` splitting
  and verbatim handling, scanning for tags with `memchr`.
- **Parser** (`src/parser.rs`, `src/tags/`, `src/varparse.rs`): builds a
  native node tree. Variables and filter expressions are parsed once, with
  lookup keys interned.
- **Renderer** (`src/render/`): walks the tree against a Rust context stack
  that mirrors `Context`'s layering. Python values are resolved through
  PyO3, using type-slot checks and exception-free misses on hot paths.
  Strings and integers take native fast paths, and dates, decimals and lazy
  objects go through native ports of Django's localisation and escaping.
- **Bridge** (`src/bridge.rs`): tags without a native implementation are
  compiled by their Python compile function against a token stream that
  mirrors stock Django's, then rendered as Python nodes inside the native
  tree.
- **Python layer** (`python/django_rust_templates/`): the `RustTemplates`
  backend, stock-compatible adapter nodes for `template.nodelist`, and
  traceback-depth shims so error reporting matches stock Django.

## Development

```bash
python -m venv .venv && . .venv/bin/activate
pip install maturin pytest hypothesis "Django==6.1.*"
maturin develop            # debug build; use --release before benchmarking
pytest && cargo test
```

```
src/               Rust engine (lexer, parser, tags, filters, renderer, bridge)
python/            Python package: backend, adapter nodes, exceptions
tests/             pytest parity suite + Hypothesis fuzzer
scripts/           Django test-suite runner, runtests.py patches, known failures
benchmarks/        bench.py (engine vs stock Django), jinja2_bench.py, realworld.py
benches/           criterion micro-benchmarks
docker/            development image used by docker-compose.yml / Makefile
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines.

## License

BSD-3-Clause, the same license as Django. See [LICENSE](LICENSE). Large parts
of this project are ports of Django's template engine; Django is © the Django
Software Foundation and individual contributors.
