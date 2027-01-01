"""Fictil pure-Python path redirection shim (zero DLL injection)."""

import os
import sys

try:
    _DATA_DIR = os.environ.get("FICTIL_DATA_DIR", "").strip()
    if _DATA_DIR:
        _PLATFORM_DIRS = {
            "user_data_dir": "data",
            "user_config_dir": "config",
            "user_cache_dir": "cache",
            "user_state_dir": "state",
            "user_log_dir": "logs",
        }

        def _make_dir_fn(subdir):
            def _fn(appname=None, appauthor=None, version=None, roaming=False, ensure_exists=False, *args, **kwargs):
                parts = [_DATA_DIR, subdir]
                if appname:
                    safe = str(appname).replace("/", "_").replace("\\", "_").replace(":", "_")
                    if safe not in ("", ".", ".."):
                        parts.append(safe)
                target = os.path.join(*parts)
                if ensure_exists:
                    os.makedirs(target, exist_ok=True)
                return target
            return _fn

        def _patch_platformdirs(mod):
            for name, subdir in _PLATFORM_DIRS.items():
                if hasattr(mod, name):
                    setattr(mod, name, _make_dir_fn(subdir))

        def _patch_qt(mod):
            qsettings = getattr(mod, "QSettings", None)
            if qsettings is None:
                return
            qt_dir = os.path.join(_DATA_DIR, "qt-settings")
            os.makedirs(qt_dir, exist_ok=True)
            fmt = qsettings.Format.IniFormat
            qsettings.setDefaultFormat(fmt)
            qsettings.setPath(fmt, qsettings.Scope.UserScope, qt_dir)
            qsettings.setPath(fmt, qsettings.Scope.SystemScope, qt_dir)

        _HOOKS = {
            "platformdirs": _patch_platformdirs,
            "PySide6.QtCore": _patch_qt,
            "PyQt6.QtCore": _patch_qt,
        }

        for _name, _hook in _HOOKS.items():
            if _name in sys.modules:
                _hook(sys.modules[_name])

        class _LoaderWrapper:
            def __init__(self, loader, hook):
                self._loader = loader
                self._hook = hook

            def create_module(self, spec):
                fn = getattr(self._loader, "create_module", None)
                return fn(spec) if fn is not None else None

            def exec_module(self, module):
                self._loader.exec_module(module)
                try:
                    self._hook(module)
                except Exception:
                    pass

            def __getattr__(self, name):
                return getattr(self._loader, name)

        class _FictilImportHook:
            def __init__(self):
                self._active = set()

            def find_spec(self, fullname, path, target=None):
                hook = _HOOKS.get(fullname)
                if hook is None or fullname in self._active:
                    return None
                self._active.add(fullname)
                try:
                    for finder in sys.meta_path:
                        if finder is self or not hasattr(finder, "find_spec"):
                            continue
                        spec = finder.find_spec(fullname, path, target)
                        if spec is not None and spec.loader is not None:
                            spec.loader = _LoaderWrapper(spec.loader, hook)
                            return spec
                    return None
                finally:
                    self._active.discard(fullname)

        sys.meta_path.insert(0, _FictilImportHook())
except Exception:
    pass
