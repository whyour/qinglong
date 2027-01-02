variable "SOURCE_COMMIT" {}
variable "SOURCE_BRANCH" {}
variable "PLATFORM" {}
variable "LIBC" {}
variable "TARGET_NAME" {}
variable "NATIVE_DIR" {}

group "default" {
  targets = SOURCE_BRANCH == "master" ? ["candidate", "python311", "upgrade"] : ["candidate", "upgrade"]
}

target "platform" {
  context = "."
  dockerfile = "deploy/docker/Dockerfile"
  platforms = [PLATFORM]
  contexts = { rustbin = NATIVE_DIR }
  args = {
    SOURCE_COMMIT = SOURCE_COMMIT
    LIBC = LIBC
    QL_BRANCH = (SOURCE_BRANCH == "rust" || SOURCE_BRANCH == "rc") ? SOURCE_BRANCH : (SOURCE_BRANCH == "master" ? "master" : "develop")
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
