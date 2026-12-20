class Conjet < Formula
  desc "Super Sonic Speed containers for macOS developers"
  homepage "https://github.com/omega13-engr/conjet"
  url "https://github.com/omega13-engr/conjet/releases/download/conjet-v3.2.10/conjet-3.2.10-macos-arm64.dmg"
  version "3.2.10"
  sha256 "e96d40f53da6b17754c0680f3fbc9dfd55786c47c15b501dafae88b4d4fc33ad"
  head do
    url "https://github.com/omega13-engr/conjet.git", branch: "main"
    depends_on "go" => :build
    depends_on "rust" => :build
  end

  livecheck do
    url "https://github.com/omega13-engr/conjet/releases"
    regex(/^conjet-v(\d+\.\d+\.\d+)$/i)
  end

  depends_on arch: :arm64
  depends_on macos: :sonoma

  def install
    if build.head?
      system "build-support/stage-macos-app.sh",
        "--configuration", "release",
        "--version", version.to_s,
        "--dist-dir", buildpath/"dist",
        "--signing-identity", "-",
        "--entitlements", buildpath/"build-support/conjet-release.entitlements",
        "--disable-sandbox"
      install_app_bundle buildpath/"dist/Conjet.app"
    else
      app_bundle = Dir["**/Conjet.app"].find { |path| File.directory?(path) }
      odie "Conjet.app is missing from the release DMG" if app_bundle.nil?

      install_app_bundle app_bundle
    end
  end

  def install_app_bundle(app_bundle)
    appdir = prefix/"Applications"
    appdir.install app_bundle

    tools = appdir/"Conjet.app/Contents/Resources/ConjetTools"
    bin.install_symlink tools/"conjet" => "conjet"
    bin.install_symlink tools/"conjetd" => "conjetd"
  end

  def caveats
    <<~EOS
      The formula installs Homebrew-managed CLI tools and keeps Conjet.app inside the keg:
        #{prefix}/Applications/Conjet.app

      For the standard one-step install of Conjet.app plus conjet/conjetd, use the cask:
        brew install --cask omega13-engr/conjet/conjet

      If CONJET_HOME points under /Volumes, grant Removable Volumes or Full Disk
      Access to your terminal app and Conjet.app in System Settings.
    EOS
  end

  test do
    assert_path_exists prefix/"Applications/Conjet.app/Contents/MacOS/Conjet"
    assert_match "Conjet manages", shell_output("#{bin}/conjet --help")
  end
end
