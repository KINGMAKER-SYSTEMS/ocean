#!/bin/sh
# Build the bench helpers with the system Swift compiler. Nothing is downloaded.
#   build/BenchHost.app   WKWebView host for the synthetic invariants suite
#   build/benchkit        observer, AX reads, fixture builders, takeover input
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/build"
app="$out/BenchHost.app/Contents"
mkdir -p "$app/MacOS" "$out"
cat > "$app/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.ocean.bench.host</string>
  <key>CFBundleName</key><string>Bench Host</string>
  <key>CFBundleExecutable</key><string>BenchHost</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>
PLIST
/usr/bin/swiftc -O -swift-version 5 -o "$app/MacOS/BenchHost" "$here/BenchHost.swift" \
  -framework AppKit -framework WebKit
/usr/bin/swiftc -O -swift-version 5 -o "$out/benchkit" "$here/benchkit.swift" \
  -framework AppKit -framework ApplicationServices -framework PDFKit -framework ScreenCaptureKit \
  -framework CoreMedia -framework ImageIO
echo "built: $app/MacOS/BenchHost $out/benchkit"
