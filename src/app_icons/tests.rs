use super::*;
use image::Rgba;

#[test]
fn parses_package_paths_and_version_codes() {
    let packages = parse_package_versions(
        "package:/data/app/~~dYBjTciidSxZHTxdVFCjhg==/com.facebook.aura/base.apk=com.facebook.aura versionCode:1061601445 minSdk:26\npackage:/data/app/~~chat==/org.example.chat/base.apk=org.example.chat versionCode:7\npackage:/data/app/old.apk=org.example.chat versionCode:5\nmalformed\n",
    );

    assert_eq!(packages["com.facebook.aura"].version_code, 1_061_601_445);
    assert_eq!(packages["org.example.chat"].version_code, 7);
}

#[tokio::test]
async fn newer_installed_versions_refresh_but_older_versions_do_not_downgrade() {
    let config = tempfile::tempdir().expect("config root");
    let paths = IconPaths::under(config.path());
    let cached = CachedIcon {
        version_code: 9,
        status: CachedIconStatus::Unsupported,
        sha256: None,
    };

    assert!(!should_extract(&paths, "org.example.chat", 7, Some(&cached)).await);
    assert!(!should_extract(&paths, "org.example.chat", 9, Some(&cached)).await);
    assert!(should_extract(&paths, "org.example.chat", 10, Some(&cached)).await);
}

#[test]
fn parses_all_apk_paths_for_a_split_package() {
    assert_eq!(
        parse_apk_paths(
            "package:/data/app/base.apk\npackage:/data/app/split_config.arm64_v8a.apk\n"
        ),
        [
            "/data/app/base.apk".to_owned(),
            "/data/app/split_config.arm64_v8a.apk".to_owned()
        ]
    );
}

#[test]
fn normalizes_png_and_webp_resources_to_png() {
    let source = DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
        2,
        2,
        Rgba([20, 40, 60, 255]),
    ));
    let png = encode_png(source.clone()).expect("encode PNG fixture");
    let webp = {
        let mut cursor = Cursor::new(Vec::new());
        source
            .write_to(&mut cursor, ImageFormat::WebP)
            .expect("encode WebP fixture");
        cursor.into_inner()
    };

    assert!(
        normalize_png(&png)
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
    assert!(
        normalize_png(&webp)
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
}

#[tokio::test]
async fn package_svg_is_selected_before_the_general_fallback() {
    let config = tempfile::tempdir().expect("config root");
    let paths = IconPaths::under(config.path());
    fs::create_dir_all(&paths.fallback).await.unwrap();
    let general = paths.general_fallback();
    let curated = paths.fallback.join("com.facebook.aura.svg");
    fs::write(&general, "<svg id='general'/>").await.unwrap();
    fs::write(&curated, "<svg id='muse'/>").await.unwrap();

    assert_eq!(
        resolve_icon(&paths, "com.facebook.aura", Some(1), None).await,
        curated
    );
    assert_eq!(
        resolve_icon(&paths, "org.example.chat", Some(1), None).await,
        general
    );
}

#[tokio::test]
async fn unchanged_cached_png_is_not_rewritten() {
    let config = tempfile::tempdir().expect("config root");
    let paths = IconPaths::under(config.path());
    fs::create_dir_all(&paths.ripped).await.unwrap();
    let bytes = encode_png(DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
        1,
        1,
        Rgba([1, 2, 3, 255]),
    )))
    .unwrap();
    let digest = sha256(&bytes);
    let path = paths.ripped_icon("org.example.chat");

    assert!(store_icon(&path, &bytes, &digest).await.unwrap());
    assert!(!store_icon(&path, &bytes, &digest).await.unwrap());
}

#[tokio::test]
async fn a_newer_shared_icon_is_kept_for_an_older_device() {
    let config = tempfile::tempdir().expect("config root");
    let paths = IconPaths::under(config.path());
    fs::create_dir_all(&paths.ripped).await.unwrap();
    let package = "org.example.chat";
    let bytes = encode_png(DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
        1,
        1,
        Rgba([1, 2, 3, 255]),
    )))
    .unwrap();
    let digest = sha256(&bytes);
    let icon_path = paths.ripped_icon(package);
    store_icon(&icon_path, &bytes, &digest).await.unwrap();
    let cached = CachedIcon {
        version_code: 9,
        status: CachedIconStatus::Ripped,
        sha256: Some(digest),
    };

    assert!(!should_extract(&paths, package, 7, Some(&cached)).await);
    assert_eq!(
        resolve_icon(&paths, package, Some(7), Some(&cached)).await,
        icon_path
    );
}

#[tokio::test]
async fn unsupported_new_version_uses_package_svg_fallback() {
    let config = tempfile::tempdir().expect("config root");
    let paths = IconPaths::under(config.path());
    fs::create_dir_all(&paths.fallback).await.unwrap();
    let curated = paths.fallback.join("org.example.chat.svg");
    fs::write(&curated, "<svg/>").await.unwrap();
    let cached = CachedIcon {
        version_code: 10,
        status: CachedIconStatus::Unsupported,
        sha256: None,
    };

    assert!(!should_extract(&paths, "org.example.chat", 10, Some(&cached)).await);
    assert_eq!(
        resolve_icon(&paths, "org.example.chat", Some(10), Some(&cached)).await,
        curated
    );
}
