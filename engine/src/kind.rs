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
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "m4v" | "mpg" | "mpeg" | "m2ts" | "bik" | "bk2" => Kind::Video,
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "heic" | "avif" | "raw" | "cr2" | "nef"
            | "arw" | "dng" | "psd" | "svg" | "ico" | "dds" | "tga" | "exr" => Kind::Image,
            "mp3" | "flac" | "wav" | "m4a" | "ogg" | "opus" | "aac" | "wma" | "aiff" | "wem" | "bnk" => Kind::Audio,
            "zip" | "7z" | "rar" | "gz" | "tar" | "xz" | "zst" | "bz2" | "cab" | "iso" | "msi" | "msix" | "whl" | "jar"
            | "nupkg" | "vsix" | "deb" | "rpm" | "tgz" | "crate" => Kind::Archive,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub" | "rtf" | "odt" | "csv" => {
                Kind::Document
            }
            "rs" | "blood" | "ts" | "js" | "mjs" | "cjs" | "tsx" | "jsx" | "py" | "c" | "h" | "cpp" | "hpp" | "cs" | "java"
            | "go" | "rb" | "php" | "html" | "css" | "json" | "yaml" | "yml" | "toml" | "xml" | "map" | "ps1" | "sh" => {
                Kind::Code
            }
            "exe" | "dll" | "sys" | "pdb" | "lib" | "a" | "o" | "obj" | "rlib" | "rmeta" | "so" | "dylib" | "node"
            | "pyd" | "mui" | "ocx" | "wasm" => Kind::Program,
            "db" | "sqlite" | "sqlite3" | "mdb" | "ldf" | "mdf" | "vhd" | "vhdx" | "vmdk" | "vdi" | "pak" | "ucas"
            | "utoc" | "uasset" | "bin" | "dat" | "gguf" | "safetensors" | "onnx" | "pack" | "cas" | "log" | "etl" | "cache" => {
                Kind::Data
            }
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
