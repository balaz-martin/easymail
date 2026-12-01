"""Fedora RPM (packaging/linux, ADR 0014): the files agree with the project.

The RPM itself is built and checked (desktop-file-validate, appstream-util,
rpmlint, import of the Rust core) by scripts/build-rpm.sh; these tests catch
a file that drifted from pyproject.toml without building the package.
"""

import configparser
import pathlib
import re
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parents[2]
PKG = ROOT / "packaging" / "linux"
APP_ID = "io.github.balaz_martin.EasyMail"


def pyproject_value(key):
    text = (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    return re.search(rf'^{key}\s*=\s*"([^"]+)"', text, re.M).group(1)


def package_version(version):
    """RPM / AppStream form of a PEP 440 version, as scripts/build-rpm.sh makes it:
    a pre-release gets "~" so that it sorts before the final release."""
    return re.sub(r"^([0-9.]+)(a|b|rc)([0-9]+)$", r"\1~\2\3", version)


def test_package_version_sorts_pre_releases_before_the_final_release():
    assert package_version("1.0.0b1") == "1.0.0~b1"
    assert package_version("1.0.0rc2") == "1.0.0~rc2"
    assert package_version("1.0.0") == "1.0.0"


def desktop_entry():
    parser = configparser.ConfigParser(interpolation=None)
    parser.optionxform = str  # keys are case-sensitive ("Name[cs]")
    parser.read(PKG / f"{APP_ID}.desktop", encoding="utf-8")
    return parser["Desktop Entry"]


def test_desktop_entry_starts_the_installed_command():
    entry = desktop_entry()
    scripts = (ROOT / "pyproject.toml").read_text(encoding="utf-8").split("[project.scripts]")[1]
    command = re.search(r'^(\S+)\s*=\s*"easymail\.app:main"', scripts, re.M).group(1)
    assert entry["Type"] == "Application"
    assert entry["Exec"].split()[0] == command == "easymail"
    assert entry["Icon"] == APP_ID and (PKG / f"{APP_ID}.svg").is_file()
    assert entry["Terminal"] == "false"
    assert "Email" in entry["Categories"].split(";")
    assert entry["GenericName[cs]"] and entry["Comment[cs]"], "Czech texts for the menu (UI language cs-CZ)"


def test_metainfo_matches_the_project():
    tree = ET.parse(PKG / f"{APP_ID}.metainfo.xml").getroot()
    assert tree.findtext("id") == APP_ID
    assert tree.findtext("project_license") == "GPL-3.0-or-later"
    assert tree.find("launchable").text == f"{APP_ID}.desktop"
    assert tree.find("provides/binary").text == "easymail"
    newest = tree.find("releases/release").get("version")
    assert newest == package_version(pyproject_value("version")), "add a <release> for the new version"


def test_spec_takes_the_version_from_the_build_script_and_installs_every_file():
    spec = (PKG / "easymail.spec").read_text(encoding="utf-8")
    assert re.search(r"^Version:\s+%\{easymail_version\}$", spec, re.M)
    assert re.search(r"^License:\s+GPL-3.0-or-later$", spec, re.M)
    # wxPython is required through the wheel metadata (python3.14dist(wxpython)).
    assert '"wxPython>=4.2.1"' in (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    assert "%changelog" in spec
    for suffix in (".desktop", ".metainfo.xml", ".svg"):
        assert f"packaging/linux/%{{app_id}}{suffix}" in spec
    assert "offline = true" in spec, "no network during the build (vendored crates)"
    script = (ROOT / "scripts" / "build-rpm.sh").read_text(encoding="utf-8")
    assert "easymail_version $RPM_VERSION" in script and "easymail_release $RELEASE" in script
    assert "easymail_upstream $VERSION" in script
    # The sed of the build script maps versions exactly like package_version().
    sed = re.search(r"sed -E '(s/[^']+/)'", script).group(1)
    assert sed == r"s/^([0-9.]+)(a|b|rc)([0-9]+)$/\1~\2\3/"
    # Source folder and dist-info keep the PEP 440 version; only Version: is mapped.
    assert "%{name}-%{easymail_upstream}.tar.gz" in spec and "-n %{name}-%{easymail_upstream}" in spec
    assert "easymail-%{easymail_upstream}.dist-info" in spec
