//! Localization hook for archive error and status messages.
//! Maps the upstream Turkish message keys to English by default; callers can still
//! install a custom translator once via [`set_translator`].

use std::sync::OnceLock;

static TRANSLATOR: OnceLock<fn(&'static str) -> &'static str> = OnceLock::new();

/// Sets the translator once (later calls are ignored).
pub fn set_translator(f: fn(&'static str) -> &'static str) {
    let _ = TRANSLATOR.set(f);
}

/// Returns `text` in English (or through the registered translator if one was set).
pub fn tr(text: &'static str) -> &'static str {
    if let Some(f) = TRANSLATOR.get() {
        return f(text);
    }
    match text {
        "4 GB'tan büyük sözlük (RAR 7)" => "Dictionary larger than 4 GB (RAR 7)",
        "7z arşivi okunamadı" => "Could not read 7z archive",
        "7z oluşturulamadı" => "Could not create 7z archive",
        "7z sıkıştırma yöntemi ya da başlık biçimi" => "7z compression method or header format",
        "7z'ye yazılamadı: {name}" => "Could not write to 7z: {name}",
        "Arşiv açılamadı: {path}" => "Could not open archive: {path}",
        "Arşiv bozuk ya da yarım inmiş; yeniden indirmeyi deneyin. (Ayrıntı: {what})" => {
            "Archive is corrupted or incomplete; try downloading it again. (Detail: {what})"
        }
        "Arşiv dosyası okunamadı: {error}" => "Could not read archive file: {error}",
        "Arşiv girdisi bildirdiğinden çok daha büyük açılıyor; durduruldu" => {
            "Archive entry expands far larger than declared; aborted"
        }
        "Arşiv girdisi okunamadı: {display}" => "Could not read archive entry: {display}",
        "Arşiv girdisi okunamadı: {name}" => "Could not read archive entry: {name}",
        "Arşiv güncellenemedi: {path}" => "Could not update archive: {path}",
        "Arşiv kaydedilemedi: {path}" => "Could not save archive: {path}",
        "Arşiv yazılamadı" => "Could not write archive",
        "bilinmeyen başlık türü" => "unknown header type",
        "bilinmeyen RAR sıkıştırma yöntemi" => "unknown RAR compression method",
        "boyutu kayıtlı olmayan dosyalar" => "files with unrecorded size",
        "Bu adda bir öğe zaten var" => "An item with this name already exists",
        "Bu arşiv biçimi düzenlenemez" => "This archive format cannot be edited",
        "Bu arşiv henüz desteklenmeyen bir özellik kullanıyor: {feature}." => {
            "This archive uses an unsupported feature: {feature}."
        }
        "Bu arşiv parola ile korunuyor." => "This archive is password-protected.",
        "Bu arşiv parolalı" => "This archive is password-protected",
        "Bu arşiv RAR 1.5/2.0'ın eski şifrelemesini kullanıyor; rustyfiles bunu açmıyor. WinRAR ya da 7-Zip açabilir." => {
            "This archive uses legacy RAR 1.5/2.0 encryption, which is not supported. Use WinRAR or 7-Zip to open it."
        }
        "Bu biçim parolayı desteklemiyor" => "This format does not support passwords",
        "Bu dosya bir arşiv değil ya da başı bozuk." => {
            "This file is not an archive or its header is corrupted."
        }
        "Bu, RAR 1.3/1.4 biçiminde çok eski bir arşiv (1990'lar); rustyfiles bu biçimi açmıyor. WinRAR ya da 7-Zip açabilir." => {
            "This is a legacy RAR 1.3/1.4 archive, which is not supported. Use WinRAR or 7-Zip to open it."
        }
        "Çok parçalı arşivin bir parçası eksik. Bütün parçaları (.part1.rar, .part2.rar… ya da .rar, .r00, .r01…) aynı klasöre koyup tekrar deneyin." => {
            "A volume of this multi-part archive is missing. Place all parts (.part1.rar, .part2.rar… or .rar, .r00, .r01…) in the same folder and try again."
        }
        "Desteklenmeyen arşiv türü" => "Unsupported archive type",
        "Desteklenmeyen arşiv türü: {path}" => "Unsupported archive type: {path}",
        "Dosya açılamadı: {path}" => "Could not open file: {path}",
        "Dosya açılamadı: {path}: {error}" => "Could not open file: {path}: {error}",
        "Dosya okunamadı: {path}" => "Could not read file: {path}",
        "Dosya oluşturulamadı: {path}" => "Could not create file: {path}",
        "Eklenecek dosya bulunamadı" => "No files found to add",
        "Eklenecek öğe yok" => "No items to add",
        "Geçersiz ad" => "Invalid name",
        "Geçersiz dosya adı" => "Invalid file name",
        "Geçersiz kaynak yolu" => "Invalid source path",
        "Güvensiz arşiv girdisi (bağlantı): {name}" => "Unsafe archive entry (symlink): {name}",
        "Güvensiz arşiv girdisi (geçersiz ad): {name}" => {
            "Unsafe archive entry (invalid name): {name}"
        }
        "Güvensiz arşiv girdisi (mutlak yol): {name}" => {
            "Unsafe archive entry (absolute path): {name}"
        }
        "Güvensiz arşiv girdisi (yol geçişi): {name}" => {
            "Unsafe archive entry (path traversal): {name}"
        }
        "İptal edildi" => "Cancelled",
        "İşlem kullanıcı tarafından durduruldu" => "Operation cancelled by user",
        "ISO çok fazla girdi içeriyor" => "ISO contains too many entries",
        "ISO dosyası açılamadı: {error}" => "Could not open ISO file: {error}",
        "ISO klasör ağacı çok derin" => "ISO directory tree is too deep",
        "ISO klasörü okunamadı: {error}" => "Could not read ISO directory: {error}",
        "ISO okunamadı (bozuk olabilir): {error}" => "Could not read ISO (may be corrupted): {error}",
        "ISO okunamadı: {error}" => "Could not read ISO: {error}",
        "Kaynak bulunamadı: {path}" => "Source not found: {path}",
        "Kaynak dosya açılamadı" => "Could not open source file",
        "Klasör okunamadı: {path}" => "Could not read folder: {path}",
        "Klasör oluşturulamadı: {path}" => "Could not create folder: {path}",
        "Kopyalanamadı: {name}" => "Could not copy: {name}",
        "Öğe bulunamadı" => "Item not found",
        "Okunamadı: {path}" => "Could not read: {path}",
        "Oluşturulamadı: {path}" => "Could not create: {path}",
        "parçalara bölünmüş ZIP" => "split ZIP archive",
        "Parola yanlış" => "Incorrect password",
        "Parola yanlış." => "Incorrect password.",
        "RAR arşivi kilitli" => "RAR archive is locked",
        "RAR dosyası oluşturulamadı" => "Could not create RAR file",
        "RAR dosyasına yazılamadı (disk dolu olabilir)" => {
            "Could not write RAR file (disk may be full)"
        }
        "RAR için yeterli bellek yok" => "Not enough memory for RAR",
        "RAR komut satırı hatası" => "RAR command-line error",
        "RAR oluşturulamadı" => "Could not create RAR archive",
        "RAR oluşturulamadı (CRC hatası)" => "Could not create RAR archive (CRC error)",
        "RAR oluşturulamadı (ölümcül hata)" => "Could not create RAR archive (fatal error)",
        "RAR parolası yanlış" => "Incorrect RAR password",
        "Rar.exe başlatılamadı" => "Could not launch Rar.exe",
        "şifreleme yöntemi" => "encryption method",
        "Silinecek öğe yok" => "No items to delete",
        "Sıkıştırılacak öğe yok" => "No items to compress",
        "Sıkıştırılmış dosya okunamadı" => "Could not read compressed file",
        "Tar arşivinde çok fazla girdi var" => "Tar archive contains too many entries",
        "Tar bağlantısı okunamadı" => "Could not read tar symlink",
        "Tar girdisi okunamadı" => "Could not read tar entry",
        "Tar okunamadı" => "Could not read tar archive",
        "UDF okunamadı: {error}" => "Could not read UDF: {error}",
        "WinRAR bulunamadı" => "WinRAR not found",
        "yazıcı durdu" => "writer stopped",
        "Yazılamadı: {path}" => "Could not write: {path}",
        "Yazılamadı: {target}" => "Could not write: {target}",
        "Yazma hatası" => "Write error",
        "Yeterli yer yok: arşiv {need} olarak açılıyor, hedefte {free} boş yer var." => {
            "Not enough free space: archive extracts to {need}, destination has {free} available."
        }
        "ZIP AES şifreleme gücü" => "ZIP AES encryption strength",
        "Zip dosyası okunamadı" => "Could not read ZIP file",
        "Zip girdi adı çözülemedi" => "Could not decode ZIP entry name",
        "Zip girdisi kopyalanamadı" => "Could not copy ZIP entry",
        "Zip girdisi okunamadı" => "Could not read ZIP entry",
        "ZIP sıkıştırma ya da şifreleme yöntemi (PKWARE güçlü şifreleme olabilir)" => {
            "ZIP compression or encryption method (may be PKWARE strong encryption)"
        }
        _ => text,
    }
}
