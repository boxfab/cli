class Boxfab < Formula
  desc "Bare-metal microVM sandboxes, snapshots, templates, secrets, usage, and MCP setup"
  homepage "https://boxfab.io"
  version "1.0.1"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/boxfab/cli/releases/download/v#{version}/boxfab-darwin-arm64.tar.gz"
      sha256 "REPLACE_WITH_DARWIN_ARM64_SHA256"
    end

    on_intel do
      url "https://github.com/boxfab/cli/releases/download/v#{version}/boxfab-darwin-x86_64.tar.gz"
      sha256 "REPLACE_WITH_DARWIN_X86_64_SHA256"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/boxfab/cli/releases/download/v#{version}/boxfab-linux-x86_64.tar.gz"
      sha256 "REPLACE_WITH_LINUX_X86_64_SHA256"
    end
  end

  def install
    bin.install "boxfab"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/boxfab --version")
  end
end
