# gen-unicode

This crate generates unicode tables and code specific for regress.

## Usage

1. Download the Unicode 17.0 data used by the checked-in tables.

    ```sh
    mkdir /tmp/ucd-17.0.0
    cd /tmp/ucd-17.0.0
    curl -LO https://www.unicode.org/Public/17.0.0/ucd/UCD.zip
    unzip UCD.zip
    curl -LO https://www.unicode.org/Public/17.0.0/emoji/emoji-sequences.txt
    curl -LO https://www.unicode.org/Public/17.0.0/emoji/emoji-zwj-sequences.txt
    ```

2. From the repository root, run the generator.

    ```sh
    cd gen-unicode
    cargo run
    ```

    The generator writes `src/unicodetables.rs`,
    `src/{property,script}_{classes,runs}.bin`, and
    `tests/unicode_property_escapes.rs`. Keep the files in `src` together. The
    property numbers in `unicodetables.rs` refer to the maps in the `.bin` files.
