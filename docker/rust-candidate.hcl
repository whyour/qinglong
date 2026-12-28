variable "SOURCE_COMMIT" {}
variable "SOURCE_BRANCH" {}
variable "PLATFORM" {}
variable "LIBC" {}
variable "TARGET_NAME" {}
variable "NATIVE_DIR" {}
variable "UPGRADE_VERIFY_KEY" { default = "" }

group "default" {
  targets = ["candidate", "python311", "upgrade"]
}

target "platform" {
  context = "."
  dockerfile = "docker/Dockerfile"
  platforms = [PLATFORM]
  contexts = { rustbin = NATIVE_DIR }
  args = {
    SOURCE_COMMIT = SOURCE_COMMIT
    UPGRADE_VERIFY_KEY = UPGRADE_VERIFY_KEY
    LIBC = LIBC
    QL_BRANCH = SOURCE_BRANCH == "rust" ? "rust" : (SOURCE_BRANCH == "master" ? "master" : "develop")
    PANEL_HOME = LIBC == "glibc" ? "/home/qinglong" : "/root"
    PANEL_USER = LIBC == "glibc" ? "qinglong" : "root"
  }
}

target "candidate" {
  inherits = ["platform"]
  target = "final"
  tags = ["ql-rust-check:${TARGET_NAME}-${SOURCE_COMMIT}"]
  output = ["type=docker,dest=./candidate.tar"]
}

target "python311" {
  inherits = ["platform"]
  target = "final"
  args = {
    PYTHON_MINOR = "3.11"
    PYTHON_CACHE = "python3"
  }
  tags = ["ql-rust-py311:${TARGET_NAME}-${SOURCE_COMMIT}"]
  output = ["type=docker,dest=./python311.tar"]
}

target "upgrade" {
  inherits = ["platform"]
  target = "upgrade"
  output = ["type=local,dest=./candidate/upgrade"]
}
