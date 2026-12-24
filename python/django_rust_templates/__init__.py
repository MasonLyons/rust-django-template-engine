"""django_rust_templates — Django template engine implemented in Rust."""
from .exceptions import UnsupportedTemplateError

from ._dtl import Engine, Template  # noqa: F401  (re-exported native classes)
from ._backend import RustTemplates  # noqa: F401


def _engine_get_template_loaders(self, template_loaders):
    """Stock `Engine.get_template_loaders` (bound onto the native Engine;
    `cached.Loader.__init__` calls it via `self.engine`)."""
    return [
        loader
        for loader in map(self.find_template_loader, template_loaders)
        if loader is not None
    ]


Engine.get_template_loaders = _engine_get_template_loaders


def _engine_deepcopy(self, memo):
    """Engines are shared configuration; a deep copy (e.g. `copy.deepcopy`
    of a form's `ErrorDict`, which holds the form renderer and its cached
    engine) shares the native engine instead of failing to pickle it."""
    return self


Engine.__deepcopy__ = _engine_deepcopy

# Traceback depth parity for Django #19827 is handled lazily on the error path
# inside native `Template.render` so happy-path renders pay zero extra Python
# wrapper frames.
__all__ = ["Engine", "Template", "RustTemplates", "UnsupportedTemplateError"]
