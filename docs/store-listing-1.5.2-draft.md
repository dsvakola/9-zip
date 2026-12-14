# 9-zip Archiver 1.5.2: Store listing text (draft, not yet entered in Partner Center)

Wording policy: no other product names in the marketing text, no claims of
equality or "fully compatible". The only product name is in the "What's new"
compatibility line and the licence credit line at the end of the description.

ZSTD, LZ4 and BROTLI creation was tested on 7 December 2026 (3 levels each,
a 3 MB file, a text file, an empty file in a subfolder): every archive
extracted byte for byte in 9-zip, and also with independent decoders (brotli
command-line tool, Python's zstd module, a separate LZ4 frame decoder).
They stay in the lists.

---

## What's new in this version (1500 characters max)

Version 1.5.2: opens and creates the main 7-Zip-compatible archive types.
- Reads about 60 archive types, recognised by their contents, including installers and files with a wrong extension.
- Creates 9Z, 7Z, ZIP, TAR, WIM, GZIP, BZIP2, XZ, ZSTD, LZ4 and BROTLI archives, with method, dictionary, word size, solid block, threads, split parts and self-extracting archives.
- Add, rename and delete files inside 7Z, ZIP, TAR and WIM archives.
- AES-256 passwords for 7Z and ZIP archives.
- New right-click menu items: Add to .9z, Add to .zip, Add to .7z, and CRC SHA Checksum. Several selected items go into one archive.
- Dialogs adapt to your display scale and text size.

## Short description

Free archive manager for Windows with its own self-healing .9z format. Opens about 60 archive types, including RAR, ISO, CAB, MSI and installers, and creates 9Z, 7Z, ZIP, TAR, WIM, GZIP, BZIP2, XZ, ZSTD, LZ4 and BROTLI.

## Description

9-zip is a free archive manager for Windows, with a two-pane file manager window, familiar menus and keyboard shortcuts, and a right-click menu in File Explorer.

9-zip also introduces .9z, an archive format that brings three features together:

**Self-healing.** A .9z archive carries Reed-Solomon recovery data. When parts of the archive are damaged, for example by a bad disk sector or a broken download, 9-zip rebuilds them automatically while extracting. You choose how much recovery data to add: Low (5%), Normal (10%) or High (20%).

**Smart-adaptive compression.** Text, code and documents are packed together with LZMA2 for a small archive. Photos, videos and other already-compressed files are stored as they are, so no time is spent trying to shrink them.

**VSA Integrity Seal.** Every file in a .9z archive carries a SHA-256 fingerprint. Testing or extracting checks every file against it, so damage never goes unnoticed.

9-zip creates 9Z, 7Z, ZIP, TAR, WIM, GZIP, BZIP2, XZ, ZSTD, LZ4 and BROTLI archives, with full control: compression method (LZMA2, LZMA, PPMd, BZip2, Deflate, Deflate64, Copy), dictionary size, word size, solid block size, CPU threads, splitting into parts (.001, .002 …) and self-extracting .exe archives. ZIP and 7Z archives can be protected with an AES-256 password, and 7Z can hide the file names too. Files inside 7Z, ZIP, TAR and WIM archives can be added, renamed and deleted.

9-zip opens, tests and extracts about 60 archive types: RAR, ISO, UDF, CAB, MSI, WIM, VHD, VHDX, VMDK, DMG, NSIS and other installers, CPIO, RPM, DEB, ARJ, LZH, CHM, SquashFS, file systems and more. It recognises an archive by its contents, so installers and files with a wrong extension open too, and an archive inside an archive opens with a double click. Split archives open from their first part. Before extracting, 9-zip guards against unsafe paths, links that point outside the folder and archives that would fill the disk.

The right-click menu in File Explorer offers Open archive, Add to archive, Add to .9z, Add to .zip, Add to .7z, Extract here, Extract to a folder, Test archive and CRC SHA Checksum. Select several files and folders to put them all into one archive.

Dialogs adapt to your display scale and text size.

Recipients need 9-zip to open .9z archives. Archives in the other formats open in other archive programs too.

Developed by Prof. Dattaraj S. Vidyasagar and Prof. Yash D. Vidyasagar, for Vidyasagar Academy.

[AWAITING PROFESSOR'S APPROVAL] Includes the unmodified 7-Zip engine (7z.dll, GNU LGPL, www.7-zip.org). RAR archives can be opened, not created.

## Product features (one per line, up to 20)

- Self-healing .9z format with Reed-Solomon recovery data
- Choose recovery data: Low 5%, Normal 10% or High 20%
- Solid LZMA2 compression for small archives
- Photos and videos are stored as they are, saving time
- SHA-256 fingerprint for every file in a .9z archive
- Opens about 60 archive types: RAR, ISO, CAB, MSI, VHD, DMG, installers and more
- Finds archives by their contents, even with a wrong extension
- Creates 9Z, 7Z, ZIP, TAR, WIM, GZIP, BZIP2, XZ, ZSTD, LZ4 and BROTLI
- Create options: method, dictionary, word size, solid block, threads
- Split archives into parts and make self-extracting .exe archives
- Add, rename and delete files inside 7Z, ZIP, TAR and WIM archives
- AES-256 passwords for 7Z and ZIP archives
- Right-click menu: Add to .9z, .zip or .7z, Extract, Test, Checksum
- Several selected items go into one archive from the right-click menu
- Test any archive for damage
- Checksums: CRC32, MD5, SHA-1 and SHA-256
- Multithreaded compression and built-in benchmark
- Dialogs adapt to your display scale and text size
- Free, with no ads and no data collection

## Search terms (unchanged)

zip, 7z, archive, extract, compress, unzip, self-healing archive

## Screenshots (store\screenshots, 6 files)

1. 1-main-window.png (1.5.2)
2. 2-add-to-archive.png (1.5.2)
3. 3-open-9z-archive.png (from 22 October)
4. 4-archive-properties.png (from 22 October)
5. 5-open-installer.png (1.5.2)
6. 6-inside-installer-folder.png (1.5.2)

## Notes for certification (replace the present text)

9-zip is a Win32 desktop archive manager. It needs runFullTrust (already approved for this product) to read and write files and folders anywhere the user chooses when creating, testing and extracting archives. It runs no background services, does not connect to the internet and collects no data.

The package includes ninezip_shell.dll, a COM IExplorerCommand handler declared in the manifest (windows.fileExplorerContextMenus and windows.comServer). It adds a "9-zip" submenu to the File Explorer right-click menu: Open archive, Add to archive, Add to .9z, Add to .zip, Add to .7z, Extract here, Extract to folder, Test archive and CRC SHA Checksum. Each command only starts 9-zip.exe with the selected paths.

The package also contains 7z.dll and 7z.sfx from 7-Zip 26.02 (Igor Pavlov, GNU LGPL), unmodified, with their licence file "7-Zip License.txt". 9-zip loads 7z.dll from its own package folder only, after checking its SHA-256, to read about 50 more archive types and to create 7Z, ZIP, TAR and WIM archives. RAR archives are only read, never created. 9-zip never runs a program found inside an archive; a self-extracting archive it makes is a file the user chooses to create.

To test: open 9-zip, select a folder, click Add, keep the format 9z and click OK. Select the new .9z file and click Test. To see self-repair, change a few bytes in the middle of the .9z with a hex editor and click Test again; 9-zip reports the repaired blocks. Right-click any file in File Explorer and open the 9-zip submenu to see Add to .7z and CRC SHA Checksum.
