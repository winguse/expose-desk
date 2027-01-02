cask "expose-desk" do
  version "0.0.1-rc2"
  sha256 "fb5fcfa8c5f8f464de09820104e01ac2a5eb13b60daf8e8a13560e3d001e8de1"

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
