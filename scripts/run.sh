#!/bin/bash

# The first argument passed by cargo is the path to the compiled binary
BINARY_PATH="$1"
BINARY_NAME=$(basename "$BINARY_PATH")
BINARY_DIR=$(dirname "$BINARY_PATH")
DLL_PATH="$BINARY_DIR/s4_mod.dll"

# if compile_shaders is invoked run it inside this folder
if [ "$BINARY_NAME" = "compile_shaders.exe" ]; then
    WINEDEBUG=-all wine "$BINARY_PATH"
    exit $?
fi

TARGET_DIR="../.."

echo "Copying $BINARY_NAME and s4_mod.dll up 3 directories..."
cp "$BINARY_PATH" "$TARGET_DIR/"
cp "$DLL_PATH" "$TARGET_DIR/"

echo "Executing from destination..."
cd "$TARGET_DIR"
wine "./$BINARY_NAME"
