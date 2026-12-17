cask "anything" do
  version "0.4.2"
  sha256 "ef96107c97e6c568a9449bb30843235a58a6c5c32d1ab65a736e099d4660acd0"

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
