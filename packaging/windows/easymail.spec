# PyInstaller build of EasyMail for Windows (one folder, no console).
# Run by scripts/build-installer.ps1; the version resource comes from
# target/pyi-build/version_info.txt, written by that script.
import os

from PyInstaller.utils.hooks import collect_submodules

spec_dir = os.path.dirname(os.path.abspath(SPEC))  # noqa: F821 (provided by PyInstaller)
repo = os.path.abspath(os.path.join(spec_dir, "..", ".."))
version_file = os.path.join(repo, "target", "pyi-build", "version_info.txt")

# Experimental HTML view (ADR 0010): wx's Edge WebView2 backend needs this
# loader next to the wx libraries; PyInstaller does not pick it up by itself.
import wx  # noqa: E402

webview_loader = os.path.join(os.path.dirname(wx.__file__), "WebView2Loader.dll")
extra_binaries = [(webview_loader, "wx")] if os.path.exists(webview_loader) else []

a = Analysis(  # noqa: F821
    [os.path.join(spec_dir, "launcher.py")],
    pathex=[],
    binaries=extra_binaries,
    datas=[],
    # UI modules are imported lazily inside functions; include all of them.
    hiddenimports=collect_submodules("easymail"),
    excludes=["tkinter", "unittest", "pytest", "pydoc_data"],
    noarchive=False,
)
pyz = PYZ(a.pure)  # noqa: F821
exe = EXE(  # noqa: F821
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name="EasyMail",
    console=False,
    version=version_file if os.path.exists(version_file) else None,
    upx=False,
)
coll = COLLECT(exe, a.binaries, a.datas, name="EasyMail", upx=False)  # noqa: F821
