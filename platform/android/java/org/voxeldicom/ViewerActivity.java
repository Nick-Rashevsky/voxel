package org.voxeldicom;

import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.util.ArrayDeque;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicReference;

public final class ViewerActivity extends NativeActivity {
    private static final int PICK_FILES = 20;
    private static final int PICK_TREE = 21;
    private static final int IMPORT_THEME = 22;
    private static final int EXPORT_THEME = 23;
    // The Rust map in poll_theme uses the same result byte values.
    private static final byte THEME_CANCELLED = 0;
    private static final byte THEME_IMPORTED = 1;
    private static final byte THEME_TOO_LARGE = 2;
    private static final byte THEME_IO_ERROR = 3;
    private static final byte THEME_EXPORTED = 4;
    private final AtomicReference<byte[]> themeDocument = new AtomicReference<>();
    private byte[] themeExport;
    private int themeLimit;
    private static final int MAX_FILES = 12000;
    private volatile String result;

    public void launchDicomPicker(int mode) {
        result = null;
        runOnUiThread(() -> {
            try {
                if (mode == 1) {
                    startActivityForResult(
                        new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE)
                            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION), PICK_TREE);
                } else {
                    // Some document providers assign ZIP and DICOM files the generic MIME type.
                    Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                        .addCategory(Intent.CATEGORY_OPENABLE)
                        .setType("*/*")
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                        .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                    startActivityForResult(pick, PICK_FILES);
                }
            } catch (RuntimeException error) {
                result = "!";
            }
        });
    }

    public String takeDicomImport() {
        String value = result;
        if (value != null) result = null;
        return value;
    }

    public void launchThemeImport(int maxBytes) {
        themeDocument.set(null);
        runOnUiThread(() -> {
            themeLimit = maxBytes;
            // DocumentsProvider implementations disagree on the MIME type for TOML.
            Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType("*/*")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            launchThemeDocument(pick, IMPORT_THEME);
        });
    }

    public void launchThemeExport(String name, byte[] bytes) {
        themeDocument.set(null);
        runOnUiThread(() -> {
            themeExport = bytes;
            Intent create = new Intent(Intent.ACTION_CREATE_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType("application/toml")
                .putExtra(Intent.EXTRA_TITLE, name)
                .addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            launchThemeDocument(create, EXPORT_THEME);
        });
    }

    private void launchThemeDocument(Intent intent, int request) {
        try {
            startActivityForResult(intent, request);
        } catch (RuntimeException error) {
            themeExport = null;
            themeStatus(THEME_IO_ERROR);
        }
    }

    public byte[] takeThemeDocument() {
        return themeDocument.getAndSet(null);
    }

    private void themeStatus(byte status) {
        themeDocument.set(new byte[] { status });
    }

    private void selectThemeDocument(int request, int status, Intent selected) {
        byte[] export = themeExport;
        themeExport = null;
        Uri uri = selected == null ? null : selected.getData();
        if (status != RESULT_OK || uri == null) {
            themeStatus(THEME_CANCELLED);
            return;
        }
        int limit = themeLimit;
        new Thread(() -> {
            try {
                if (request == IMPORT_THEME) {
                    readThemeDocument(uri, limit);
                } else {
                    if (export == null) throw new IOException("missing theme");
                    try (OutputStream out = getContentResolver().openOutputStream(uri, "wt")) {
                        if (out == null) throw new IOException("theme destination");
                        out.write(export);
                    }
                    themeStatus(THEME_EXPORTED);
                }
            } catch (IOException | RuntimeException error) {
                themeStatus(THEME_IO_ERROR);
            }
        }, "voxel-theme-document").start();
    }

    private void readThemeDocument(Uri uri, int limit) throws IOException {
        ByteArrayOutputStream data = new ByteArrayOutputStream();
        data.write(THEME_IMPORTED);
        try (InputStream in = getContentResolver().openInputStream(uri)) {
            if (in == null) throw new IOException("theme document");
            byte[] buffer = new byte[8192];
            while (true) {
                // Read one byte past the limit to distinguish EOF from a larger document.
                int count = in.read(buffer, 0, Math.min(buffer.length, limit + 2 - data.size()));
                if (count < 0) break;
                if (data.size() - 1 + count > limit) {
                    themeStatus(THEME_TOO_LARGE);
                    return;
                }
                data.write(buffer, 0, count);
            }
        }
        themeDocument.set(data.toByteArray());
    }

    @Override
    protected void onActivityResult(int request, int status, Intent selected) {
        super.onActivityResult(request, status, selected);
        if (request == IMPORT_THEME || request == EXPORT_THEME) {
            selectThemeDocument(request, status, selected);
            return;
        }
        if (request != PICK_FILES && request != PICK_TREE) return;
        if (status != RESULT_OK || selected == null) {
            result = "";
            return;
        }
        new Thread(() -> copySelection(request, selected), "voxel-import").start();
    }

    private void copySelection(int request, Intent selected) {
        File destination = null;
        try {
            File parent = new File(getCacheDir(), "voxel-imports");
            if (!parent.isDirectory() && !parent.mkdirs()) throw new IOException("cache");
            destination = Files.createTempDirectory(parent.toPath(), "dicom-").toFile();
            int count = request == PICK_TREE
                ? copyTree(selected.getData(), destination)
                : copyFiles(selected, destination);
            if (count == 0) throw new IOException("empty selection");
            result = destination.getAbsolutePath();
        } catch (IOException | RuntimeException error) {
            if (destination != null) removeTree(destination);
            result = "!";
        }
    }

    private int copyFiles(Intent selected, File folder) throws IOException {
        ClipData files = selected.getClipData();
        if (files == null) {
            Uri uri = selected.getData();
            if (uri == null) return 0;
            copyFile(uri, displayName(uri), folder, 0);
            return 1;
        }
        int count = files.getItemCount();
        if (count > MAX_FILES) throw new IOException("too many files");
        for (int i = 0; i < count; i++) {
            Uri uri = files.getItemAt(i).getUri();
            copyFile(uri, displayName(uri), folder, i);
        }
        return count;
    }

    private int copyTree(Uri tree, File folder) throws IOException {
        ArrayDeque<String> directories = new ArrayDeque<>();
        directories.add(DocumentsContract.getTreeDocumentId(tree));
        String[] fields = {
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE
        };
        int files = 0;
        int visited = 0;
        while (!directories.isEmpty()) {
            Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, directories.remove());
            try (Cursor cursor = getContentResolver().query(children, fields, null, null, null)) {
                if (cursor == null) throw new IOException("folder");
                while (cursor.moveToNext()) {
                    if (++visited > MAX_FILES) throw new IOException("too many files");
                    String id = cursor.getString(0);
                    if (DocumentsContract.Document.MIME_TYPE_DIR.equals(cursor.getString(2))) {
                        directories.add(id);
                    } else {
                        copyFile(DocumentsContract.buildDocumentUriUsingTree(tree, id),
                            cursor.getString(1), folder, files++);
                    }
                }
            }
        }
        return files;
    }

    private String displayName(Uri uri) {
        try (Cursor row = getContentResolver().query(uri,
                new String[] { OpenableColumns.DISPLAY_NAME }, null, null, null)) {
            return row != null && row.moveToFirst() ? row.getString(0) : null;
        }
    }

    private void copyFile(Uri uri, String name, File folder, int index) throws IOException {
        boolean zip = name != null && name.toLowerCase(Locale.ROOT).endsWith(".zip");
        if (!zip) zip = "application/zip".equals(getContentResolver().getType(uri));
        File file = new File(folder, index + (zip ? ".zip" : ".dcm"));
        try (InputStream in = getContentResolver().openInputStream(uri);
             FileOutputStream out = new FileOutputStream(file)) {
            if (in == null) throw new IOException("file");
            byte[] buffer = new byte[131072];
            int count;
            while ((count = in.read(buffer)) != -1) out.write(buffer, 0, count);
        }
    }

    private static void removeTree(File file) {
        File[] children = file.listFiles();
        if (children != null) for (File child : children) removeTree(child);
        file.delete();
    }

    public void showGraphicsError() {
        runOnUiThread(() -> new AlertDialog.Builder(this)
            .setTitle("Voxel DICOM")
            .setMessage("Не удалось запустить графику. / Could not initialize graphics.")
            .setPositiveButton(android.R.string.ok, (dialog, which) -> finish())
            .show());
    }
}
