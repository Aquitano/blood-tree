//! File categories.

/// The text after the last dot, or an empty string.
pub fn extension(file_name: &str) -> &str {
    file_name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Video,
    Image,
    Audio,
    Archive,
    Document,
    Code,
    Program,
    Data,
    Other,
}

impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::Video,
        Kind::Image,
        Kind::Audio,
        Kind::Archive,
        Kind::Document,
        Kind::Code,
        Kind::Program,
        Kind::Data,
        Kind::Other,
    ];

    pub fn of(file_name: &str) -> Kind {
        Kind::of_extension(&extension(file_name).to_ascii_lowercase())
    }

    /// Takes the extension in lowercase and without its dot.
    pub fn of_extension(extension: &str) -> Kind {
        match extension {
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "m4v" | "mpg" | "mpeg" | "m2ts" | "bik" | "bk2" | "m4s"
            | "vob" | "flv" | "ogv" | "3gp" => Kind::Video,
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "heic" | "avif" | "raw" | "cr2"
            | "nef" | "arw" | "dng" | "psd" | "svg" | "ico" | "dds" | "tga" | "exr" | "cr3" | "orf" | "rw2" | "raf"
            | "jxl" | "jfif" | "xcf" | "kra" | "ai" | "psp" | "dcp" | "psb" => Kind::Image,
            "mp3" | "flac" | "wav" | "m4a" | "ogg" | "opus" | "aac" | "wma" | "aiff" | "wem" | "bnk" | "mid"
            | "midi" | "m4b" | "aif" | "caf" => Kind::Audio,
            "zip" | "7z" | "rar" | "gz" | "tar" | "xz" | "zst" | "bz2" | "cab" | "iso" | "msi" | "msix" | "whl"
            | "jar" | "nupkg" | "vsix" | "deb" | "rpm" | "tgz" | "crate" | "archive" | "asar" | "mrpack" | "jmod"
            | "pkg" | "msu" | "msp" | "apk" | "appx" | "msixbundle" | "dmg" | "lz4" | "br" | "lzma" | "rpa" => Kind::Archive,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub" | "rtf" | "odt" | "csv"
            | "eml" | "msg" | "pst" | "mobi" | "azw3" | "tex" | "odp" | "ods" | "srt" => Kind::Document,
            "rs" | "blood" | "ts" | "js" | "mjs" | "cjs" | "tsx" | "jsx" | "py" | "c" | "h" | "cpp" | "hpp" | "cs"
            | "java" | "go" | "rb" | "php" | "html" | "css" | "json" | "yaml" | "yml" | "toml" | "xml" | "map"
            | "ps1" | "sh" | "kt" | "swift" | "lua" | "vue" | "svelte" | "scss" | "sql" | "hlsl" | "cmake"
            | "gradle" | "ipynb" | "zig" | "dart" => Kind::Code,
            "exe" | "dll" | "sys" | "pdb" | "lib" | "a" | "o" | "obj" | "rlib" | "rmeta" | "so" | "dylib" | "node"
            | "pyd" | "mui" | "ocx" | "wasm" | "pyc" | "class" | "jsa" | "com" | "efi" | "drv" => Kind::Program,
            "db" | "sqlite" | "sqlite3" | "mdb" | "ldf" | "mdf" | "vhd" | "vhdx" | "vmdk" | "vdi" | "pak" | "ucas"
            | "utoc" | "uasset" | "bin" | "dat" | "gguf" | "safetensors" | "onnx" | "pack" | "cas" | "log" | "etl"
            | "cache" | "vpk" | "bdt" | "w3speech" | "bundle" | "mca" | "sst" | "ldb" | "db3" | "qcow2" | "img"
            | "vmem" | "ress" | "resource" | "assets" | "blob" | "npy" | "npz" | "pt" | "parquet" | "jsonl"
            | "fbmod" | "locres" | "arrow" | "feather" | "ckpt" | "blend" | "blend1" | "fbx" | "glb" | "gltf"
            | "uexp" | "ubulk" | "umap" | "bsa" | "ba2" | "wad" | "pck" | "idx" | "ttf" | "otf" | "ttc" | "woff"
            | "woff2" | "pma" | "tmp" | "bak" | "old" | "backup" | "dmp" | "mdmp" | "hprof" => Kind::Data,
            _ => Kind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Video => "Video",
            Kind::Image => "Images",
            Kind::Audio => "Audio",
            Kind::Archive => "Archives",
            Kind::Document => "Documents",
            Kind::Code => "Code",
            Kind::Program => "Programs",
            Kind::Data => "Data",
            Kind::Other => "Other",
        }
    }
}
