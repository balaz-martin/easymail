# EasyMail for Fedora: native RPM on the system Python and wxPython (ADR 0014).
#
# Built by scripts/build-rpm.sh, which passes:
#   easymail_version  RPM form of the pyproject.toml version (1.0.0b1 -> 1.0.0~b1,
#                     so a pre-release sorts before the final release)
#   easymail_upstream pyproject.toml version as is (source folder, dist-info)
#   easymail_release  build stamp YYYYMMDDHHMM.git<commit>
# The source tarball holds the git commit and the vendored crates
# (cargo vendor), so the build runs without network access.
#
# Unsigned preview build ("nepodepsaný předběžný build"): not for
# distribution until the RPM is signed (specification §19, §24).

%{!?easymail_version: %{error: build with scripts/build-rpm.sh (easymail_version is not set)}}
%{!?easymail_upstream: %{error: build with scripts/build-rpm.sh (easymail_upstream is not set)}}
%{!?easymail_release: %{error: build with scripts/build-rpm.sh (easymail_release is not set)}}

%global app_id io.github.balaz_martin.EasyMail
# The Rust release build carries no debug information worth a -debuginfo package.
%global debug_package %{nil}

Name:           easymail
Version:        %{easymail_version}
Release:        0.%{easymail_release}%{?dist}
Summary:        Accessible email client for keyboard and screen readers

License:        GPL-3.0-or-later
URL:            https://github.com/balaz-martin/easymail
Source0:        %{name}-%{easymail_upstream}.tar.gz

ExclusiveArch:  x86_64

BuildRequires:  rust >= 1.85
BuildRequires:  cargo
BuildRequires:  maturin
BuildRequires:  python3-devel
BuildRequires:  python3-pip
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  make
# OpenSSL and SQLCipher are compiled from source by the crates.
BuildRequires:  perl-interpreter
BuildRequires:  perl(FindBin)
BuildRequires:  perl(IPC::Cmd)
BuildRequires:  perl(File::Compare)
BuildRequires:  perl(File::Copy)
BuildRequires:  perl(Time::Piece)
# Secret Service client (D-Bus).
BuildRequires:  pkgconfig(dbus-1)
BuildRequires:  binutils
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib

# wxPython (>= 4.2.1) and python(abi) are required automatically from the
# wheel metadata (python3.14dist(wxpython)) and the extension module.
Requires:       xdg-utils
# A Secret Service provider: the database key and the passwords live there,
# EasyMail does not start without one and never stores secrets in files.
Recommends:     (gnome-keyring or kf6-kwallet)
# Sounds; without it only the system bell is used.
Recommends:     libcanberra-gtk3
# The experimental HTML view (ADR 0010); plain text works without it.
Suggests:       python3-wxpython4-webview

%description
EasyMail is a desktop email client built for full keyboard control and
screen readers (Orca on Linux). IMAP and POP3 with SMTP; plain text by
default, no automatic remote content; local data in a SQLCipher-encrypted
database whose key is kept in the Secret Service.

Unsigned preview build for testing; not for distribution.

%prep
%autosetup -n %{name}-%{easymail_upstream}
# Crates from the tarball only, never from the network.
mkdir -p .cargo
cat > .cargo/config.toml <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"

[net]
offline = true
EOF

%build
export CARGO_HOME="$PWD/.cargo-home"
maturin build --release --frozen --offline \
    --interpreter %{python3} \
    --compatibility linux --auditwheel skip \
    --out wheels

%install
%{python3} -m pip install --no-deps --no-index --no-compile --no-warn-script-location \
    --root %{buildroot} --prefix %{_prefix} wheels/*.whl
# The Rust extension: symbols are not needed (no -debuginfo package).
strip --strip-unneeded %{buildroot}%{python3_sitearch}/easymail/easymail_python.*.so
dist_info=$(echo %{buildroot}%{python3_sitearch}/easymail-*.dist-info)
rm -f "$dist_info/direct_url.json"
echo rpm > "$dist_info/INSTALLER"
sed -i '/direct_url.json/d' "$dist_info/RECORD"

desktop-file-install --dir=%{buildroot}%{_datadir}/applications \
    packaging/linux/%{app_id}.desktop
install -Dpm 0644 packaging/linux/%{app_id}.metainfo.xml \
    %{buildroot}%{_metainfodir}/%{app_id}.metainfo.xml
install -Dpm 0644 packaging/linux/%{app_id}.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.desktop
appstream-util validate-relax --nonet %{buildroot}%{_metainfodir}/%{app_id}.metainfo.xml
# The Rust core loads into the system Python (no wx needed for this).
PYTHONPATH=%{buildroot}%{python3_sitearch} %{python3} -c \
    "import easymail.easymail_python as m; assert hasattr(m, 'EasyMailCorePy')"

%files
%license LICENSE
%doc README.md docs/linux.md
%{_bindir}/easymail
%{python3_sitearch}/easymail/
%{python3_sitearch}/easymail-%{easymail_upstream}.dist-info/
%{_datadir}/applications/%{app_id}.desktop
%{_metainfodir}/%{app_id}.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg

%changelog
* Sun Nov 29 2026 Martin Baláž - %{version}-%{release}
- First RPM for Fedora (ADR 0014): native package on the system Python and
  wxPython, unsigned preview build
