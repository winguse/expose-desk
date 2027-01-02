cask "expose-desk" do
  version "0.0.1-rc"
  sha256 "41dd3c48c6d15c41e5ee9c818b793147550a9e430cf77ca5fbb2e554a97336b8"

  url "https://github.com/winguse/expose-desk/releases/download/v#{version}/expose-desk-macos-arm64.zip"
  name "expose-desk"
  desc "Control your Mac from any browser through an expose-rs tunnel"
  homepage "https://github.com/winguse/expose-desk"

  depends_on arch: :arm64
  depends_on macos: ">= :sonoma"

  app "Expose Desk.app"
  binary "#{appdir}/Expose Desk.app/Contents/MacOS/expose-desk"

  caveats <<~EOS
    expose-desk is not notarized by Apple, so macOS blocks the first start.
    Allow it in System Settings > Privacy & Security > Open Anyway, or run:
      xattr -dr com.apple.quarantine "#{appdir}/Expose Desk.app"
  EOS
end
