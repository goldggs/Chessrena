# Third-party notices

## Kaneo chess piece set

The Kaneo chess piece artwork is by Kadagaden and is distributed under the Creative Commons Attribution 4.0 International license (CC BY 4.0).

- Source: https://github.com/Kadagaden/chess-pieces/tree/master/chess_kaneo
- License: https://creativecommons.org/licenses/by/4.0/
- Included originals: `assets/chesspieces/kaneo/*.svg`
- The PNG sprites bundled for the desktop UI are rasterized from those SVGs. The API's board SVG embeds the original vector artwork.

The artwork is inspired by Chess.com's Neo set; it is not Chess.com artwork.

## Stockfish (optional, downloaded by the user)

Chessrena does not bundle Stockfish in its installer or portable package. If the user explicitly chooses **Download and install Stockfish**, Chessrena downloads the official Stockfish 19 Windows x64 universal release archive directly from the Stockfish project, verifies its SHA-256 digest, and extracts the engine and its accompanying `Copying.txt` license notice into the user's local application-data directory. Stockfish is a separate program licensed under GNU GPL v3; it is not linked into Chessrena.

- Official release: https://github.com/official-stockfish/Stockfish/releases/tag/sf_19
- Project source and GPL v3 licensing: https://github.com/official-stockfish/Stockfish
- SHA-256 of the official archive used by the installer: `3c8bf1f9ea66a09350a40df4f632288285ac206d99f33ab5842c408fc30b48a7`

The user can uninstall Stockfish by removing `%LOCALAPPDATA%\Chessrena\stockfish.exe` and `%LOCALAPPDATA%\Chessrena\Stockfish-COPYING.txt`.
