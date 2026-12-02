# Builds UDF 1.02 and 2.50 test ISOs (2.50 uses a metadata partition) with
# Windows' IMAPI2, for tests/udf_images.rs. Usage: .\make-udf-isos.ps1 -Out <folder>
param([string]$Out)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Out | Out-Null
$src = Join-Path $Out "tree"
if (Test-Path $src) { Remove-Item -Recurse -Force $src }
New-Item -ItemType Directory -Force "$src\sources", "$src\efi\boot", "$src\many", "$src\Ünïcödé dir" | Out-Null
$rng = [System.Random]::new(42)
function Write-Random($path, $len) { $b = New-Object byte[] $len; $rng.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
Write-Random "$src\sources\big.bin" (3MB + 123)
Write-Random "$src\efi\boot\bootx64.efi" 70000
[IO.File]::WriteAllBytes("$src\empty.txt", [byte[]]@())
[IO.File]::WriteAllText("$src\one.txt", "x")
[IO.File]::WriteAllText("$src\Ünïcödé dir\日本語.txt", "unicode name")
for ($i = 0; $i -lt 300; $i++) { [IO.File]::WriteAllText("$src\many\file_with_a_longish_name_$i.txt", "file $i") }

Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
public static class StreamSaver {
  public static void Save(object comStream, string path) {
    IStream s = (IStream)comStream;
    var buf = new byte[1 << 20];
    IntPtr pRead = Marshal.AllocHGlobal(4);
    try {
      using (var f = File.Create(path)) {
        while (true) {
          s.Read(buf, buf.Length, pRead);
          int n = Marshal.ReadInt32(pRead);
          if (n <= 0) break;
          f.Write(buf, 0, n);
        }
      }
    } finally { Marshal.FreeHGlobal(pRead); }
  }
}
"@

foreach ($rev in 0x102, 0x250) {
  $fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
  $fsi.FileSystemsToCreate = 4       # UDF only, like Microsoft's ISOs
  $fsi.UDFRevision = $rev
  $fsi.FreeMediaBlocks = 0           # no size limit
  $fsi.VolumeName = "RUSSUS_TEST"
  $fsi.Root.AddTree($src, $false)
  $img = $fsi.CreateResultImage()
  $iso = Join-Path $Out ("udf-{0:x}.iso" -f $rev)
  [StreamSaver]::Save($img.ImageStream, $iso)
  "{0} {1}" -f $iso, (Get-Item $iso).Length
}
