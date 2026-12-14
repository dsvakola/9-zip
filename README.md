# 9-zip - Archive Manager for Windows

<p><a href="https://apps.microsoft.com/detail/9n7vcjrqjq3w"><img src="https://get.microsoft.com/images/en-us%20dark.svg" width="200" alt="Get 9-zip Archiver from Microsoft"/></a></p>

**9-zip** is a free archive manager for Windows that works like 7-Zip and adds its own self-healing **.9z** format.

Developed by **Prof. Dattaraj S. Vidyasagar & Prof. Yash D. Vidyasagar**, for **Vidyasagar Academy**.
Official Website: [https://vsa.edu.in/](https://vsa.edu.in/)  
Software Catalog: [https://github.com/dsvakola/software](https://github.com/dsvakola/software)  
Repository: [https://github.com/dsvakola/9-zip](https://github.com/dsvakola/9-zip)  
Email: [softinquiry@vsa.edu.in](mailto:softinquiry@vsa.edu.in)

---

## Formats

### Create (11 formats)

| # | Format | Extension | Methods and options | Password | Change inside (add, rename, delete) |
|---|---|---|---|---|---|
| 1 | **9Z** | `.9z` | Solid LZMA2, smart-adaptive, recovery data 5/10/20 % | - | - |
| 2 | 7Z | `.7z` | LZMA2, LZMA, PPMd, BZip2, Deflate, Copy; dictionary, word size, solid block, threads; parts (`.001`); self-extracting `.exe` | AES-256, file names hidden too | Yes |
| 3 | ZIP | `.zip` | Deflate, Deflate64, BZip2, LZMA, PPMd, Store; parts (`.001`) | AES-256 (ZipCrypto archives are read) | Yes |
| 4 | TAR | `.tar` | None (container); parts | - | Yes |
| 5 | WIM | `.wim` | Windows Imaging Format | - | Yes |
| 6 | GZIP | `.tar.gz` | Deflate | - | - |
| 7 | BZIP2 | `.tar.bz2` | Burrows-Wheeler | - | - |
| 8 | XZ | `.tar.xz` | LZMA2 | - | - |
| 9 | ZSTD | `.tar.zst` | Zstandard | - | - |
| 10 | LZ4 | `.tar.lz4` | LZ4 frame | - | - |
| 11 | BROTLI | `.tar.br` | Brotli | - | - |

Adding to an existing 7z, ZIP, TAR or WIM archive works like 7-Zip: *Add and replace*, *Update and add*, *Freshen existing* or *Synchronise*. Before an archive is changed, the old one goes to the Recycle Bin. RAR archives are never created.

Archives made by 9-zip in 7z, zip, tar, wim, gz, bz2, xz and zst open in 7-Zip. Standard 7-Zip cannot open `.lz4`, `.br` or `.9z`.

### Open, test and extract (about 60 types, Windows)

| Group | Types |
|---|---|
| Common archives | 9Z, 7Z, ZIP (also ZIPX, JAR, APK, DOCX, XLSX, EPUB …), RAR 4 and RAR 5 (read only), TAR, GZ, BZ2, XZ, LZMA, ZST, LZ4, BR, Z, CAB, ARJ, LZH/LHA, CPIO, AR/DEB, RPM, XAR/PKG |
| Installers and programs | NSIS installers, MSI/MSP (Compound), self-extracting `.exe` files, CHM help, PE/ELF/Mach-O sections |
| Disk and file-system images | ISO, UDF, WIM/SWM/ESD, VHD, VHDX, VMDK, VDI, QCOW2, DMG, HFS, APFS, NTFS, FAT, EXT, SquashFS, CramFS, MBR, GPT, APM, UEFI, Android sparse/LP images |
| Other | Split archives (`.001`, `.zip.001`, `.part1.rar` …) opened from the first part, Intel HEX, SWF, FLV, Base64 |

9-zip recognises an archive by its contents, not only by its name, so installers and files with a wrong or missing extension open too. An archive inside an archive opens with a double click. Protected ZIP, 7z and RAR archives ask for the password and say clearly when it is wrong.

Before extracting, 9-zip guards against unsafe names (`..`, absolute paths, drive letters, reserved Windows names), links that point outside the folder and archives that would fill the disk (it shows the unpacked size and asks first). It never runs anything from an archive.

The extra types use the 7-Zip engine (`7z.dll`, see *Licence* below). Without it, and on Linux, 9-zip opens its 10 built-in formats (9Z, ZIP, 7Z, TAR, GZ, BZ2, XZ, ZST, LZ4, BR).

---

## The .9z format

The .9z format brings three features together:

1. **Self-healing.** Reed-Solomon recovery data is stored inside the archive. When blocks are damaged (bad disk sectors, a broken download), 9-zip rebuilds them automatically while extracting. The amount is chosen in the Add to Archive window:
   - Low: 5% extra size
   - Normal: 10% extra size (default)
   - High: 20% extra size

   Recovery blocks are spread out, so one long damaged stretch (up to about 1 MB in every 10 MB at Normal) can be repaired. The header and the block index are each stored twice.
2. **Smart-adaptive compression.** Text, code and documents are packed together in solid LZMA2 blocks, sorted by type, as 7-Zip does. Photos, videos and other already-compressed files are stored as they are, so no time is wasted on them.
3. **VSA Integrity Seal.** Every file carries a SHA-256 fingerprint, checked whenever the archive is tested or extracted.

Compared with 7-Zip on the same folder (74 MB, 516 files), a Normal .9z was about 13% larger than 7-Zip's .7z: 10% of that is the recovery data. With 4 threads, 9-zip packed it in 12.5 s, against 15.2 s for 7-Zip.

Recipients need 9-zip to open .9z archives.

---

## Technology

- **Shell:** Tauri v2, using the WebView2 runtime built into Windows.
- **Backend:** Rust (stable, MSVC). All file and archive work runs on background threads with progress and cancel.
- **Frontend:** TypeScript (strict), Vite, plain HTML and CSS. Light theme.

---

## Building

**Windows:** double-click `Build 9-zip.bat`. It runs `pnpm install` and `pnpm tauri build`, then copies the results into `Release/`:

- `Release/9-zip_<version>_x64-setup.exe`: installer
- `Release/9-zip_<version>_x64-portable.exe`: portable program
- `Release/7z.dll`, `Release/7z.sfx` and `Release/7-Zip License.txt`: the 7-Zip engine; keep them next to the portable program

For the Microsoft Store package, run `powershell -ExecutionPolicy Bypass -File msix\build-msix.ps1` afterwards. It makes `Release/9-zip-Archiver_<version>.0_x64.msix`.

**Linux:** run `./build-linux.sh`. It puts the `.deb`, `.rpm` and `.AppImage` packages into `Release/`.

pnpm is the only package manager used for this project.

---

## Licence and copyright

Copyright © 2026 Prof. Dattaraj S. Vidyasagar & Prof. Yash D. Vidyasagar, for Vidyasagar Academy.

This program is free software: you can redistribute it and/or modify it under the terms of the **GNU General Public License** as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

See the [`LICENSE`](LICENSE) file for the full license text.

The Windows packages also contain `7z.dll` and `7z.sfx` from 7-Zip 26.02 by Igor Pavlov, unmodified, under their own licence (`7-Zip License.txt`, GNU LGPL with the unRAR restriction). The wording for NOTICE and the About box is in [`docs/7zip-licence-notes.md`](docs/7zip-licence-notes.md) (draft, awaiting approval).
