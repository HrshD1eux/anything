cask "anything" do
  version "0.8.3"
  sha256 "d6d4aac0637273a50cb432c499b577c69e997b8f48dde95160482e8e604c76aa"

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
