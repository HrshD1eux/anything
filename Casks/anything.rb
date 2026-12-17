cask "anything" do
  version "0.4.1"
  sha256 "1d81c54a0e66c26103092c57c17596d518f08a5260dafcbc1d0dde7bd0939d7e"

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
