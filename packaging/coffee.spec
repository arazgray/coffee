Name: coffee-media-player
Version: %{coffee_version}
Release: 1
Summary: Coffee native media player
License: MIT AND ISC AND Apache-2.0 AND BSD-2-Clause
URL: https://github.com/arazgray/coffee
Requires: mpv-libs >= 0.41
Requires: xdg-utils
Recommends: (xdg-desktop-portal or kdialog)
Recommends: libheif, LibRaw, fontconfig, polkit
%global debug_package %{nil}

%description
Video, photo, and music playback with libmpv.

%install
install -Dm755 "$COFFEE_PROJECT/target/release/coffee" "%{buildroot}%{_bindir}/coffee"
install -Dm644 "$COFFEE_PROJECT/assets/coffee.desktop" "%{buildroot}%{_datadir}/applications/coffee.desktop"
install -Dm644 "$COFFEE_PROJECT/assets/icon.png" "%{buildroot}%{_datadir}/icons/hicolor/512x512/apps/coffee-media-player.png"
install -Dm644 "$COFFEE_PROJECT/LICENSE" "%{buildroot}%{_licensedir}/coffee-media-player/LICENSE"
install -Dm644 "$COFFEE_PROJECT/assets/LUCIDE-LICENSE" "%{buildroot}%{_licensedir}/coffee-media-player/LUCIDE-LICENSE"
install -Dm644 "$COFFEE_PROJECT/packaging/PHOTO-CODEC-NOTICES.txt" "%{buildroot}%{_licensedir}/coffee-media-player/PHOTO-CODEC-NOTICES.txt"
install -Dm644 "$COFFEE_PROJECT/packaging/Apache-2.0.txt" "%{buildroot}%{_licensedir}/coffee-media-player/Apache-2.0.txt"
install -Dm644 "$COFFEE_PROJECT/packaging/JPEG-XR-LICENSE.txt" "%{buildroot}%{_licensedir}/coffee-media-player/JPEG-XR-LICENSE.txt"
install -Dm644 "$COFFEE_PROJECT/packaging/TRACKER-LICENSE.txt" "%{buildroot}%{_licensedir}/coffee-media-player/TRACKER-LICENSE.txt"

%files
%{_bindir}/coffee
%{_datadir}/applications/coffee.desktop
%{_datadir}/icons/hicolor/512x512/apps/coffee-media-player.png
%license %{_licensedir}/coffee-media-player
