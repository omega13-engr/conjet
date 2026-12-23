class ConjetQemu < Formula
  desc "QEMU x86_64 system emulator with Darwin free-page reclamation for Conjet"
  homepage "https://github.com/omega13-engr/conjet"
  url "https://download.qemu.org/qemu-11.2.0.tar.xz"
  sha256 "baae6eac4a6dbeffaff194e23f0fe7f72514480071bb2d0f0e9b70c3b4aaded5"
  license "GPL-2.0-only"

  depends_on "libtool" => :build
  depends_on "meson" => :build
  depends_on "ninja" => :build
  depends_on "pkgconf" => :build
  depends_on "python-setuptools" => :build
  depends_on "python@3.15" => :build
  depends_on arch: :arm64
  depends_on "dtc"
  depends_on "glib"
  depends_on "libslirp"
  depends_on "lima"
  depends_on "lima-additional-guestagents"
  depends_on :macos
  depends_on "pixman"
  depends_on "qemu" # qemu-img and EFI firmware
  depends_on "zstd"

  deny_network_access!
  patch :DATA

  def install
    ENV["LIBTOOL"] = "glibtool"
    rm Dir["python/wheels/meson-*.whl"]
    inreplace "pythondeps.toml", /^"wheel" = .*\n/, ""

    mkdir "conjet-build" do
      system "../configure", "--prefix=#{prefix}", "--datadir=#{Formula["qemu"].opt_share}",
             "--cc=#{ENV.cc}", "--host-cc=#{ENV.cc}",
             "--extra-cflags=-I#{Formula["dtc"].opt_include}", "--extra-ldflags=-L#{Formula["dtc"].opt_lib}",
             "--target-list=x86_64-softmmu", "--without-default-features",
             "--disable-werror", "--disable-download", "--disable-docs", "--disable-pvg",
             "--disable-hvf", "--disable-cocoa", "--disable-gtk", "--disable-sdl",
             "--disable-tools", "--disable-guest-agent", "--disable-plugins",
             "--disable-debug-info", "--disable-rust", "--enable-tcg", "--enable-slirp",
             "--enable-fdt=system", "--enable-virtfs", "--enable-pixman", "--enable-zstd",
             "--enable-system", "--enable-coroutine-pool", "--with-pkgversion=Conjet"
      system "ninja", "qemu-system-x86_64"
      bin.install "qemu-system-x86_64" => "conjet-qemu-system-x86_64"
    end
  end

  test do
    emulator = bin/"conjet-qemu-system-x86_64"
    assert_match "Conjet", shell_output("#{emulator} --version")
    assert_match "free-page-reporting", shell_output("#{emulator} -device virtio-balloon-pci,help")
  end
end

__END__
--- a/include/system/ramblock.h
+++ b/include/system/ramblock.h
@@ -115,4 +115,5 @@
 /* @offset: the offset within the RAMBlock */
 int ram_block_discard_range(RAMBlock *rb, uint64_t offset, size_t length);
+void ram_block_discard_reported(RAMBlock *rb, uint64_t offset, size_t length);
 int ram_block_discard_shared_range(RAMBlock *rb, uint64_t offset,
                                    size_t length);
--- a/hw/virtio/virtio-balloon.c
+++ b/hw/virtio/virtio-balloon.c
@@ -366,5 +366,5 @@
             }

-            ram_block_discard_range(rb, ram_offset, size);
+            ram_block_discard_reported(rb, ram_offset, size);
         }

--- a/system/physmem.c
+++ b/system/physmem.c
@@ -4265,4 +4265,35 @@
 }

+void ram_block_discard_reported(RAMBlock *rb, uint64_t offset, size_t length)
+{
+#if defined(__APPLE__) && defined(MADV_FREE_REUSABLE)
+    /*
+     * The guest has isolated these pages until we complete the reporting
+     * descriptor. Only TCG's private, anonymous, writable RAM is eligible.
+     * In particular, never replace an accelerator or caller-owned mapping.
+     * Darwin DONTNEED alone leaves dirty anonymous pages resident. Discard
+     * the old backing before atomically replacing it with zero-fill memory.
+     */
+    if (tcg_enabled() && rb->fd < 0 && rb->guest_memfd_private < 0 &&
+        !(rb->flags & (RAM_SHARED | RAM_PREALLOC | RAM_PROTECTED |
+                       RAM_READONLY | RAM_PMEM | RAM_NAMED_FILE)) &&
+        rb->page_size == qemu_real_host_page_size() &&
+        length && offset <= rb->used_length &&
+        length <= rb->used_length - offset &&
+        QEMU_IS_ALIGNED(offset | length, rb->page_size) &&
+        QEMU_PTR_IS_ALIGNED(rb->host, rb->page_size)) {
+        void *host = rb->host + offset;
+
+        if (!madvise(host, length, MADV_FREE_REUSABLE)) {
+            if (!qemu_ram_remap_mmap(rb, offset, length)) {
+                return;
+            }
+            madvise(host, length, MADV_FREE_REUSE);
+        }
+    }
+#endif
+    ram_block_discard_range(rb, offset, length);
+}
+
 int ram_block_discard_range(RAMBlock *rb, uint64_t offset, size_t length)
 {
