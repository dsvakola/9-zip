# 7-Zip engine in 9-zip: licence notes (DRAFT)

Status: draft for Professor's approval (updated for 9-zip 1.5.0). Nothing in
this file has been copied into LICENSE, NOTICE or the About box yet. The Store
listing (`store/store-listing.md`) carries the Store paragraph below, marked
"DRAFT for Professor's approval".

## What 9-zip ships

| Item | File | Size | SHA-256 |
|---|---|---|---|
| 7-Zip engine | `7z.dll` (x64) | 1,906,688 bytes | `69FD4DF057985C40E510E2FAC182881C7F85E90AA13EC703F763A8FDB2CE61F8` |
| Self-extractor module | `7z.sfx` (x64) | 215,040 bytes | `B46B816DF1F76DE1C698FADA3C3747F71C7C38EB6BB9BA714B0AB7FEF1CA40DE` |
| Licence text | `7-Zip License.txt` (the official `License.txt`, unchanged) | 6,031 bytes | `519AC0A4BDED9C18EA02E0AFB71F663D8C47373BD9FACD3AC96A79F51D77765D` |

- From: 7-Zip 26.02 by Igor Pavlov, https://www.7-zip.org/ (file and product version 26.02).
- Source code: https://www.7-zip.org/ and https://github.com/ip7z/7zip
- Kept in the project at `src-tauri/vendor/7-zip/`.

Where the files go:

- NSIS installer: `7z.dll`, `7z.sfx` and `7-Zip License.txt` in the program folder.
- Portable: the same three files next to `9-zip_<version>_x64-portable.exe` in the Release folder. Without them the portable program still opens its 10 built-in formats and says clearly that the others need 7z.dll.
- MSIX (Microsoft Store): the same three files in the package root.
- Linux builds: not included (Windows files). Linux keeps the 10 built-in formats.

## How 9-zip uses them

- 7z.dll and 7z.sfx are separate, unmodified files. 9-zip loads 7z.dll at run time with `LoadLibraryExW`, by full path, from its own program folder only, after checking the SHA-256 above; any other file is refused. 9-zip is not statically linked with any 7-Zip code.
- 9-zip calls only 7z.dll's public plugin interface: `CreateObject`, `GetNumberOfFormats`, `GetHandlerProperty2`, `IInArchive` (open, list, test, extract), and since 1.5.0 `IOutArchive` with `ISetProperties` (create and change 7z, ZIP, TAR and WIM archives).
- For a self-extracting archive, 9-zip writes the unmodified `7z.sfx` (SHA-256 checked) in front of a normal 7z archive, exactly as 7-Zip does. 9-zip never runs it.
- 9-zip never creates RAR archives and offers no RAR option anywhere (RAR is read only).

## Licence points

1. **GNU LGPL (most of 7-Zip).** Shipping 7z.dll and 7z.sfx as separate, unmodified files, with the licence text and a link to the source, meets the LGPL's conditions for using a library. 9-zip's own GPL-3.0 licence is compatible with this.
   - The SHA-256 check stops users from swapping in another 7z.dll. The LGPL asks that users can replace the library. Two choices:
     - (a) keep the check (safer against a planted DLL) and say in NOTICE how to rebuild 9-zip with another hash (9-zip's source is GPL, so this is possible), or
     - (b) relax it to "any 7z.dll whose version resource says 7-Zip", loaded from the program folder only.
   - Recommendation: (a). It is the safer choice and keeps the LGPL promise through 9-zip's own open source. The NOTICE draft below uses (a).
2. **unRAR restriction.** 7-Zip's RAR decoder comes from unRAR source code. It may be used to *read* RAR archives, never to build a RAR compressor. 9-zip only reads RAR. This is stated in the NOTICE draft and the Store paragraph.
3. **BSD 3-clause and 2-clause licences** (some code in 7z.dll): `License.txt` says binary redistributions must reproduce the related licence information. Shipping `License.txt` unchanged next to 7z.dll does this.

## Draft: the whole new NOTICE file (to replace NOTICE after approval)

Two things in the present NOTICE also need correcting: it still says "Version 1.2.0", and its "Logo:" line holds a path on the development PC (which also contains a name that must not appear in project files). The draft drops that line.

```
9-zip - Archive Manager for Windows
Version 1.5.0

Developed by:
Prof. Dattaraj S. Vidyasagar & Prof. Yash D. Vidyasagar
for Vidyasagar Academy

Official Website: https://vsa.edu.in/software/
Software Catalog: https://github.com/dsvakola/software
Repository: https://github.com/dsvakola/9-zip
Contact: softinquiry@vsa.edu.in

Copyright © 2026 Prof. Dattaraj S. Vidyasagar & Prof. Yash D. Vidyasagar.
Licensed under the GNU General Public License Version 3 (GPL-3.0-only).

Third-party software (Windows version)

9-zip for Windows includes 7z.dll and 7z.sfx from 7-Zip 26.02,
Copyright (C) 1999-2026 Igor Pavlov, https://www.7-zip.org/ .
They are distributed unmodified, as separate files, under the GNU Lesser
General Public License version 2.1 or later, with the unRAR licence
restriction and BSD licences for some parts. See "7-Zip License.txt" next to
9-zip.exe. The source code of 7-Zip is available at https://www.7-zip.org/
and https://github.com/ip7z/7zip .

9-zip uses 7z.dll to open, list, test and extract archives, and to create and
change 7z, ZIP, TAR and WIM archives. The RAR code is used only to read RAR
archives; 9-zip cannot create RAR archives.

9-zip loads only the 7z.dll it was released with (checked by SHA-256). To use
another build of 7z.dll, change DLL_SHA256 in
src-tauri/src/engine/sevenzip_bridge.rs and rebuild 9-zip from its source code.
```

## Draft line for the About box

> Uses the 7-Zip engine (7z.dll 26.02, GNU LGPL, Igor Pavlov, www.7-zip.org). RAR: read only.

## Draft paragraph for the Store listing

> 9-zip includes the 7-Zip engine (7z.dll by Igor Pavlov, GNU LGPL, www.7-zip.org), unmodified. RAR archives can be opened and extracted, not created.

## Store policy check (to confirm before submission)

- An MSIX may contain ordinary unsigned x64 files (DLL, SFX module) in its package folder; the Store signs the package. No problem seen; WACK results are in `Release/wack-dev-pc-1.5.0/`.
- The Store asks that third-party licences be named when they apply. The paragraph above does this.
- 7z.sfx is a stub that becomes part of archives the user creates; 9-zip never starts it. The certification notes in `store/store-listing.md` say so.
- No policy problem seen so far. Professor's decision is needed before any Store submission.
