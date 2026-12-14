7-Zip engine used by 9-zip on Windows
======================================

7z.dll in this folder is the official, unmodified file from 7-Zip 26.02 (x64)
by Igor Pavlov, https://www.7-zip.org/ . Source code: https://www.7-zip.org/
and https://github.com/ip7z/7zip .

  File:        7z.dll
  Version:     26.02 (file and product version)
  Size:        1,906,688 bytes
  SHA-256:     69FD4DF057985C40E510E2FAC182881C7F85E90AA13EC703F763A8FDB2CE61F8
  Licence:     GNU LGPL, with the unRAR licence restriction for the RAR
               reader, and BSD licences for some code (see License.txt).

9-zip loads this file at run time from its own program folder and uses it
only to open, list, test and extract archives. 9-zip never changes it and
never uses it to create RAR archives.

To update it: copy 7z.dll and License.txt from a new official 7-Zip x64
release, then update the version, size and SHA-256 above.
