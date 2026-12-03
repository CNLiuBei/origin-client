//! 离线下载里和平台无关的规则：文件叫什么名字、用什么扩展名。

const MAX_NAME_BYTES: usize = 180;
const FALLBACK_NAME: &str = "视频";

/// 下载下来的文件用什么扩展名：先看服务器上的文件名，再看容器格式，都没有就当 mp4
#[uniffi::export]
pub fn download_extension(path: Option<String>, container: Option<String>) -> String {
    let from_path = path.as_deref().and_then(|path| {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        name.rsplit_once('.').map(|(_, extension)| extension.to_string()).filter(|extension| !extension.is_empty())
    });
    let raw = from_path.or_else(|| container.as_deref().and_then(|container| container.split(',').next()).map(str::to_string)).unwrap_or_default();
    let cleaned: String = raw.chars().filter(|character| character.is_alphanumeric()).collect::<String>().to_lowercase();
    if cleaned.is_empty() { "mp4".to_string() } else { cleaned }
}

/// 下载下来的文件名。留在系统允许的长度里，并带上服务器，避免两台服务器的同号条目写到同一个文件。
/// `label` 是给人看的那部分：电影是片名，剧集是“剧名 第几季第几集 集名”。
#[uniffi::export]
pub fn download_file_name(label: String, server_id: String, item_id: String, extension: String) -> String {
    let cleaned: String = label.chars().map(|character| if "/:\\?%*|\"<>\n\r\t".contains(character) { ' ' } else { character }).collect();
    let short = |text: &str| text.chars().take(8).collect::<String>();
    let suffix = format!(" [{}-{}].{extension}", short(&server_id), short(&item_id));
    let mut base = cleaned.trim().to_string();
    if base.is_empty() {
        base = FALLBACK_NAME.to_string();
    }
    while base.len() + suffix.len() > MAX_NAME_BYTES && base.pop().is_some() {}
    base = base.trim().to_string();
    if base.is_empty() {
        base = FALLBACK_NAME.to_string();
    }
    base + &suffix
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_comes_from_the_file_then_the_container() {
        assert_eq!(download_extension(Some("/media/电影/A.B.MKV".into()), Some("mov,mp4".into())), "mkv");
        assert_eq!(download_extension(Some("/media/noext".into()), Some("mov,mp4".into())), "mov");
        assert_eq!(download_extension(None, None), "mp4");
        assert_eq!(download_extension(Some("/a/b.".into()), Some("../".into())), "mp4");
    }

    #[test]
    fn names_are_safe_unique_and_short() {
        let name = download_file_name("剧名 S01E02 第二集: 归来/上".into(), "ABCDEF0123-XYZ".into(), "123456789".into(), "mkv".into());
        assert_eq!(name, "剧名 S01E02 第二集  归来 上 [ABCDEF01-12345678].mkv");
        assert_eq!(download_file_name("  ".into(), "S".into(), "1".into(), "mp4".into()), "视频 [S-1].mp4");
        let long = download_file_name("长".repeat(200), "S".into(), "1".into(), "mp4".into());
        assert!(long.len() <= 180 && long.ends_with(" [S-1].mp4") && long.starts_with("长"));
    }
}
