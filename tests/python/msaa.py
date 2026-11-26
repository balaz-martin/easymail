"""The accessible name a screen reader gets for a window (Windows MSAA).

NVDA, JAWS and Narrator ask the window's IAccessible for accName. For native
controls without their own text (edit, spin, list, combo box), Windows
derives it from the text label created just before the control; wx's
SetName() does not change it. Tests use this to check what is really read.
"""

import ctypes
import sys
from ctypes import POINTER, Structure, Union, byref, c_long, c_ushort, c_void_p, wintypes

AVAILABLE = sys.platform == "win32"

if AVAILABLE:
    _oleacc = ctypes.oledll.oleacc
    _oleaut = ctypes.windll.oleaut32
    _oleaut.SysFreeString.argtypes = [c_void_p]

    class _GUID(Structure):
        _fields_ = [("d1", wintypes.DWORD), ("d2", wintypes.WORD), ("d3", wintypes.WORD), ("d4", ctypes.c_ubyte * 8)]

    class _VarUnion(Union):
        _fields_ = [("lVal", c_long), ("raw", ctypes.c_byte * 16)]

    class _VARIANT(Structure):
        _fields_ = [("vt", c_ushort), ("r1", c_ushort), ("r2", c_ushort), ("r3", c_ushort), ("u", _VarUnion)]

    # {618736E0-3C3D-11CF-810C-00AA00389B71}
    _IID_IAccessible = _GUID(0x618736E0, 0x3C3D, 0x11CF, (ctypes.c_ubyte * 8)(0x81, 0x0C, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71))
    _OBJID_CLIENT = -4
    _VT_I4 = 3
    _GET_ACC_NAME = 10  # vtable index: IUnknown 3 + IDispatch 4 + accParent, accChildCount, accChild
    _RELEASE = 2


def focus_hwnd(window) -> int:
    """The window that really gets the keyboard focus: a wx.SpinCtrl is an
    up-down control with a separate edit ("buddy") the user types into."""
    hwnd = window.GetHandle()
    if isinstance(window, __import__("wx").SpinCtrl):
        buddy = ctypes.windll.user32.SendMessageW(wintypes.HWND(hwnd), 0x046A, 0, 0)  # UDM_GETBUDDY
        if buddy:
            return buddy
    return hwnd


def accessible_name(window) -> str:
    """accName of the focusable window's client object (CHILDID_SELF), or ""."""
    acc = c_void_p()
    _oleacc.AccessibleObjectFromWindow(wintypes.HWND(focus_hwnd(window)), wintypes.DWORD(_OBJID_CLIENT & 0xFFFFFFFF),
                                       byref(_IID_IAccessible), byref(acc))
    try:
        vtable = ctypes.cast(acc, POINTER(POINTER(c_void_p))).contents
        get_name = ctypes.WINFUNCTYPE(ctypes.HRESULT, c_void_p, _VARIANT, POINTER(c_void_p))(vtable[_GET_ACC_NAME])
        child = _VARIANT()
        child.vt = _VT_I4
        child.u.lVal = 0
        bstr = c_void_p()
        try:
            get_name(acc, child, byref(bstr))
        except OSError:
            return ""
        if not bstr.value:
            return ""
        text = ctypes.wstring_at(bstr.value)
        _oleaut.SysFreeString(bstr)
        return text
    finally:
        release = ctypes.WINFUNCTYPE(ctypes.c_ulong, c_void_p)(vtable[_RELEASE])
        release(acc)
