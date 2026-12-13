%global debug_package %{nil}
%define _build_id_links none
%global __os_install_post %{nil}

Name:           komirachat
Version:        %{pkg_version}
Release:        %{pkg_release}
Summary:        Modern Matrix desktop client built with matrix-rust-sdk and Slint
License:        Unspecified
URL:            https://github.com/Aloys233/KomiraChat
ExclusiveArch:  x86_64

AutoReqProv:    no
Requires:       libfreetype.so.6()(64bit)
Requires:       libfontconfig.so.1()(64bit)
Requires:       libstdc++.so.6()(64bit)
Requires:       libgcc_s.so.1()(64bit)

%description
KomiraChat is a modern Matrix desktop client built with matrix-rust-sdk and Slint,
supporting MSC4186 Simplified Sliding Sync, E2EE, system tray integration, and
dual bubble/compact chat layouts.

%install
rm -rf %{buildroot}
install -Dm755 "%{bin_path}" "%{buildroot}%{_bindir}/komirachat"
install -Dm644 "%{src_dir}/packaging/linux/komirachat.desktop" "%{buildroot}%{_datadir}/applications/komirachat.desktop"
install -Dm644 "%{src_dir}/ui/assets/logo.png" "%{buildroot}%{_datadir}/icons/hicolor/256x256/apps/komirachat.png"
install -Dm644 "%{src_dir}/ui/assets/logo_64.png" "%{buildroot}%{_datadir}/icons/hicolor/64x64/apps/komirachat.png"
if [ -f "%{src_dir}/README.md" ]; then
    install -Dm644 "%{src_dir}/README.md" "%{buildroot}%{_docdir}/komirachat/README.md"
fi

%post
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q "%{_datadir}/applications" || :
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "%{_datadir}/icons/hicolor" || :
fi

%postun
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q "%{_datadir}/applications" || :
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "%{_datadir}/icons/hicolor" || :
fi

%files
%{_bindir}/komirachat
%{_datadir}/applications/komirachat.desktop
%{_datadir}/icons/hicolor/256x256/apps/komirachat.png
%{_datadir}/icons/hicolor/64x64/apps/komirachat.png
%doc %{_docdir}/komirachat/README.md
