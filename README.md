<div align="center">

# 📎 Add Attachments

**Add files to Discord messages you already sent.**

A [Sunbird](https://github.com/sunbird-tools/sunbird) port of [**AddAttachments**](https://github.com/Vendicated/Vencord/tree/main/src/plugins/addAttachments), the [Vencord](https://github.com/Vendicated/Vencord) plugin by [**@lumap**](https://github.com/lumap).

</div>

## Install

In Discord, go to **Settings → Sunbird → Plugins → + URL** and paste:

```
https://github.com/proimpacts/add-attachments/blob/main/dist/add-attachments.wasm
```

Accept the **native** permission prompt. The plugin uses it to open your system's file picker.

## Use

- **Right-click** your message → **Add Attachments** → pick a file. It's added right away.
- **While editing** a message, click the **+** next to the emoji button, or press **Ctrl+V** with a copied file, image or screenshot. It uploads and attaches by itself, no Enter needed.

| | Windows | macOS | Linux |
| --- | :---: | :---: | :---: |
| Right-click → Add Attachments | ✅ | ✅ | ✅* |
| + in the edit box | ✅ | ❌ | ❌ |
| Ctrl+V while editing | ✅ | ❌ | ❌ |

\* Linux needs `zenity`, `kdialog`, `yad` or `qarma`. Without one of them, or without the native permission, the plugin types `/attach` for you instead.

## Compared to lumap's original

| [lumap's AddAttachments](https://github.com/Vendicated/Vencord/tree/main/src/plugins/addAttachments) | This port |
| --- | --- |
| Button on your own messages | ✅ |
| Opens the file picker | ✅ Windows, macOS, Linux |
| Same checks: own messages, no voice messages, 10-file cap | ✅ |
| Same upload flow: upload slots → storage → edit | ✅ |
| Button inside the edit box | ✅ Windows, with an \"Add Attachments\" label |
| Paste files while editing | ✅ Windows: files, copied images and screenshots |


## Build

Copy the plugin into a Sunbird checkout's `plugins/` folder and run `cargo build --release -p add-attachments --target wasm32-unknown-unknown`. The picker libraries live in [`native/`](native) and are built with [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild). Update their hashes in `lib_for` after a rebuild.

## Credits

All credit for the idea and design goes to [**@lumap**](https://github.com/lumap), who made [AddAttachments for Vencord](https://github.com/Vendicated/Vencord/pull/3202). Thanks to the [Vencord](https://github.com/Vendicated/Vencord) team and to [Sunbird](https://github.com/sunbird-tools/sunbird) for the plugin API.

Licensed GPL-3.0-or-later, like Vencord.
