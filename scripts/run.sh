#!/bin/bash

# The first argument passed by cargo is the path to the compiled binary
BINARY_PATH="$1"
BINARY_NAME=$(basename "$BINARY_PATH")

TARGET_DIR="../.."

echo "Copying $BINARY_NAME up 3 directories..."
cp "$BINARY_PATH" "$TARGET_DIR/"

echo "Executing from destination..."
cd "$TARGET_DIR"
wine "./$BINARY_NAME"