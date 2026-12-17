cask "anything" do
  version "0.4.3"
  sha256 "7c7033973564cf46bea104189605f833c3d36115d4d22c361a4df18cd573e47e"

  url "https://github.com/HrshD1eux/anything/releases/download/v#{version}/Anything-#{version}-macos-arm64.dmg"
  name "Anything"
  desc "Fast desktop file search, disk-usage analyzer, and BLAKE3 duplicate finder"
  homepage "https://hrshd1eux.github.io/anything/"

  app "Anything.app"
  binary "#{appdir}/Anything.app/Contents/MacOS/anything-cli"
  binary "#{appdir}/Anything.app/Contents/MacOS/anything-service"

  zap trash: [
    "~/Library/Application Support/Anything",
  ]
end
