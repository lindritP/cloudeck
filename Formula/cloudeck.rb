# Written by .github/workflows/release.yml for every release; changes here are overwritten.
class Cloudeck < Formula
  desc "Terminal UI for AWS: browse and act on resources across services"
  homepage "https://github.com/lindritP/cloudeck"
  version "1.2.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/lindritP/cloudeck/releases/download/v1.2.0/cloudeck-1.2.0-aarch64-apple-darwin.tar.gz"
      sha256 "91bfb616d0e7cd70c6177f2cc1c95e3ed79ae675086f0cebdfbb2fdb668d4d7b"
    end
    on_intel do
      url "https://github.com/lindritP/cloudeck/releases/download/v1.2.0/cloudeck-1.2.0-x86_64-apple-darwin.tar.gz"
      sha256 "3a1c1bd2918152016495f4d0bb51bde211a957c38136a48b0ee2be474093c37a"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lindritP/cloudeck/releases/download/v1.2.0/cloudeck-1.2.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "50830b62ffe92a8b53eead9b3f44590b466454e5112dc9c6976598d63775ae66"
    end
    on_intel do
      url "https://github.com/lindritP/cloudeck/releases/download/v1.2.0/cloudeck-1.2.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "f55e485b51db6f53388444f0e51400a35c93569390116327ed8f65173de0bda3"
    end
  end

  def install
    bin.install "cloudeck"
  end

  test do
    assert_match "cloudeck #{version}", shell_output("#{bin}/cloudeck --version")
  end
end
