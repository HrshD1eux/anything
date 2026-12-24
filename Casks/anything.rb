cask "anything" do
  version "0.6.1"
  sha256 "441831a9b1ef1fe4051199b513fb18bba20bbbf012ea8e5870189b277d8c8df2"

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
