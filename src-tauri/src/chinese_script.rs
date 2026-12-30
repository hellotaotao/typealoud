// Writes Chinese transcripts in the characters the user reads: Qwen answers in
// Simplified whatever the speaker uses, so Taiwan and Hong Kong readers need
// the final text converted (OpenCC's tables, through `ferrous-opencc`).
//
// Characters only, never words. OpenCC's "with Taiwan phrases" profile also
// swaps vocabulary (通過 → 透過, 文件 → 檔案, 審核 → 稽核), which would change
// what was said; a Taiwanese speaker already says 軟體.
//
// The tables read Simplified and would turn a correct 干擾 into 幹擾, so one
// text is converted once: the parts of a long dictation are converted for the
// preview only, and the final text starts again from what the engine wrote.
// Text that arrives in Traditional anyway, from another engine or from polish,
// is recognised and left as it is.

use ferrous_opencc::{config::BuiltinConfig, OpenCC};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
  /// Leaves the engine's text alone.
  Simplified,
  Taiwan,
  HongKong,
}

pub const AUTO: &str = "auto";

/// Anything unrecognised means "auto": the config file is user-editable.
pub fn normalize_setting(value: &str) -> &'static str {
  match value.trim() {
    "simplified" => "simplified",
    "taiwan" => "taiwan",
    "hongkong" => "hongkong",
    _ => AUTO,
  }
}

/// The script a BCP 47 tag reads, or None when it is not Chinese.
fn script_of_locale(tag: &str) -> Option<Script> {
  let tag = tag.trim().replace('_', "-").to_ascii_lowercase();
  let mut parts = tag.split(['-', '.', '@']);
  let language = parts.next()?;
  if language != "zh" && language != "yue" {
    return None;
  }
  let parts: Vec<&str> = parts.collect();
  let has = |part: &str| parts.contains(&part);
  if has("hans") {
    Some(Script::Simplified)
  } else if has("hk") || has("mo") || (language == "yue" && !has("cn")) {
    Some(Script::HongKong)
  } else if has("hant") || has("tw") {
    Some(Script::Taiwan)
  } else {
    Some(Script::Simplified)
  }
}

/// What the computer says about its reader.
#[derive(Default)]
struct Signals {
  /// The system's language list, most preferred first.
  locales: Vec<String>,
  /// Languages of the enabled keyboards and input methods.
  keyboards: Vec<String>,
  /// "TW", "HK", ...
  region: Option<String>,
}

impl Signals {
  fn read() -> Self {
    let locales: Vec<String> = sys_locale::get_locales().collect();
    let region = system::region().or_else(|| locales.first().and_then(|tag| region_of_locale(tag)));
    Self { keyboards: system::keyboard_languages(), region, locales }
  }

  /// In order of how much each says: the first Chinese system language, the
  /// Chinese keyboards when they agree, then a region that reads Traditional.
  /// The last two are for people whose system is entirely in English.
  fn script(&self) -> Option<Script> {
    self
      .locales
      .iter()
      .find_map(|tag| script_of_locale(tag))
      .or_else(|| self.keyboard_script())
      .or_else(|| self.region_script())
  }

  fn region_script(&self) -> Option<Script> {
    match self.region.as_deref()? {
      "TW" => Some(Script::Taiwan),
      "HK" | "MO" => Some(Script::HongKong),
      _ => None,
    }
  }

  fn keyboard_script(&self) -> Option<Script> {
    let scripts: Vec<Script> = self.keyboards.iter().filter_map(|tag| script_of_locale(tag)).collect();
    if scripts.is_empty() {
      return None;
    }
    if scripts.contains(&Script::Simplified) {
      // Both kinds side by side say nothing.
      return scripts.iter().all(|script| *script == Script::Simplified).then_some(Script::Simplified);
    }
    // macOS reports Cangjie as plain "zh-Hant", in Hong Kong too.
    if scripts.contains(&Script::HongKong) || self.region_script() == Some(Script::HongKong) {
      Some(Script::HongKong)
    } else {
      Some(Script::Taiwan)
    }
  }
}

fn region_of_locale(tag: &str) -> Option<String> {
  tag
    .split(['.', '@'])
    .next()?
    .split(['-', '_'])
    .skip(1)
    .find(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()))
    .map(str::to_ascii_uppercase)
}

/// `auto` follows an explicit Chinese interface language, then the computer.
fn resolve(setting: &str, ui_language: &str, signals: &Signals) -> Script {
  match normalize_setting(setting) {
    "simplified" => return Script::Simplified,
    "taiwan" => return Script::Taiwan,
    "hongkong" => return Script::HongKong,
    _ => {}
  }
  let system = signals.script();
  match script_of_locale(ui_language) {
    // The interface has one Traditional version, so the system tells the
    // two regions apart.
    Some(Script::Taiwan) if system == Some(Script::HongKong) => Script::HongKong,
    Some(script) => script,
    None => system.unwrap_or(Script::Simplified),
  }
}

pub fn from_config(config: &crate::settings::AppConfig) -> Script {
  if dictates_japanese(config) {
    return Script::Simplified;
  }
  if normalize_setting(&config.chinese_script) != AUTO {
    return resolve(&config.chinese_script, "", &Signals::default());
  }
  resolve(AUTO, &config.ui_language, &Signals::read())
}

/// Japanese was picked as the spoken language, for an engine that follows that
/// setting. Names such as 株式会社 hold no kana that would give them away.
fn dictates_japanese(config: &crate::settings::AppConfig) -> bool {
  let ignores_language = config.provider == crate::local_asr::LOCAL_PROVIDER
    && crate::local_asr::normalize_local_model_id(&config.model) != crate::local_asr::NEMOTRON_MODEL_ID;
  config.language == "ja" && !ignores_language
}

/// For the few Chinese strings shown outside the web interface.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn for_interface(ui_language: &str) -> Script {
  resolve(AUTO, ui_language, &Signals::read())
}

/// Reads the saved setting. An unreadable config keeps the engine's text.
pub fn current() -> Script {
  crate::settings::read_config().map_or(Script::Simplified, |config| from_config(&config))
}

#[cfg(target_os = "macos")]
mod system {
  use core_foundation::array::{CFArray, CFArrayRef};
  use core_foundation::base::{CFType, CFTypeRef, TCFType};
  use core_foundation::dictionary::CFDictionaryRef;
  use core_foundation::string::{CFString, CFStringRef};
  use std::sync::Mutex;

  static KEYBOARDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

  #[link(name = "Carbon", kind = "framework")]
  extern "C" {
    static kTISPropertyInputSourceCategory: CFStringRef;
    static kTISCategoryKeyboardInputSource: CFStringRef;
    static kTISPropertyInputSourceLanguages: CFStringRef;
    fn TISCreateInputSourceList(properties: CFDictionaryRef, include_all_installed: u8) -> CFArrayRef;
    fn TISGetInputSourceProperty(source: CFTypeRef, key: CFStringRef) -> CFTypeRef;
  }

  /// Text Input Sources only answers on the main thread, so the list is read
  /// there and kept for the threads that finish a dictation.
  pub fn refresh_keyboards() {
    let languages = enabled_languages();
    *KEYBOARDS.lock().unwrap_or_else(|error| error.into_inner()) = languages;
  }

  fn enabled_languages() -> Vec<String> {
    let mut languages = Vec::new();
    unsafe {
      let list = TISCreateInputSourceList(std::ptr::null(), 0);
      if list.is_null() {
        return languages;
      }
      let sources: CFArray<CFType> = CFArray::wrap_under_create_rule(list);
      let keyboard = CFString::wrap_under_get_rule(kTISCategoryKeyboardInputSource);
      for source in sources.iter() {
        let category = TISGetInputSourceProperty(source.as_CFTypeRef(), kTISPropertyInputSourceCategory);
        // Leaves out the emoji palette and dictation.
        if category.is_null() || CFString::wrap_under_get_rule(category.cast()) != keyboard {
          continue;
        }
        let property = TISGetInputSourceProperty(source.as_CFTypeRef(), kTISPropertyInputSourceLanguages);
        if property.is_null() {
          continue;
        }
        let listed: CFArray<CFString> = CFArray::wrap_under_get_rule(property.cast());
        // The first one is what the source is for; the rest it can also type.
        if let Some(language) = listed.get(0) {
          languages.push(language.to_string());
        }
      }
    }
    languages
  }

  pub fn keyboard_languages() -> Vec<String> {
    KEYBOARDS.lock().unwrap_or_else(|error| error.into_inner()).clone()
  }

  // Its replacement, regionCode, needs macOS 14.
  #[allow(deprecated)]
  pub fn region() -> Option<String> {
    objc2_foundation::NSLocale::currentLocale().countryCode().map(|code| code.to_string())
  }
}

#[cfg(target_os = "windows")]
mod system {
  use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
  use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayoutList;

  /// Windows lists only display languages as the system's, so a Chinese input
  /// language beside an English display language shows up here alone.
  pub fn keyboard_languages() -> Vec<String> {
    unsafe {
      let count = GetKeyboardLayoutList(0, std::ptr::null_mut());
      if count <= 0 {
        return Vec::new();
      }
      let mut layouts = vec![std::ptr::null_mut(); count as usize];
      let filled = GetKeyboardLayoutList(count, layouts.as_mut_ptr()).max(0) as usize;
      layouts.truncate(filled);
      // The low word of a layout handle is its language.
      layouts.into_iter().filter_map(|layout| super::tag_of_langid(layout as usize as u16)).map(String::from).collect()
    }
  }

  /// The regional format, which is set apart from the display language.
  pub fn region() -> Option<String> {
    let mut name = [0u16; 85];
    let length = unsafe { GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
    let length = usize::try_from(length).ok()?.checked_sub(1)?;
    super::region_of_locale(&String::from_utf16_lossy(&name[..length]))
  }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod system {
  pub fn keyboard_languages() -> Vec<String> {
    Vec::new()
  }

  pub fn region() -> Option<String> {
    None
  }
}

#[cfg(target_os = "macos")]
pub use system::refresh_keyboards;

#[cfg(any(target_os = "windows", test))]
fn tag_of_langid(langid: u16) -> Option<&'static str> {
  match langid {
    0x0404 => Some("zh-TW"),
    0x0804 => Some("zh-CN"),
    0x0C04 => Some("zh-HK"),
    0x1004 => Some("zh-SG"),
    0x1404 => Some("zh-MO"),
    _ => None,
  }
}

// OpenCC follows each region's official glyph standard, which differs from
// what people there type in a few characters.
fn everyday_taiwan(c: char) -> char {
  match c {
    '臺' => '台',
    '賬' => '帳',
    '汙' => '污',
    // Undoes the table's 幺 → 么, which a second pass would read as 麼.
    '么' => '幺',
    _ => c,
  }
}

fn everyday_hong_kong(c: char) -> char {
  match c {
    '説' => '說',
    '脱' => '脫',
    '閲' => '閱',
    '鋭' => '銳',
    '税' => '稅',
    '悦' => '悅',
    '蜕' => '蛻',
    '兑' => '兌',
    '温' => '溫',
    '藴' => '蘊',
    '愠' => '慍',
    '羣' => '群',
    '麪' => '麵',
    '鈎' => '鉤',
    '衞' => '衛',
    '户' => '戶',
    '啓' => '啟',
    _ => c,
  }
}

/// Characters Simplified Chinese and Japanese both write (会, 国, 学): those of
/// the tables' Simplified side that are in the Japanese set JIS X 0208.
const SHARED_WITH_JAPANESE: &str = "与个乱争从会体侠侭俣偬儿内册写冲决况凄凉凛凭刹剥励区医却厦厨厩厮参双叙号听咏咤嘘嘱国坏堕壮声奥学宝寝寿将尽届属屡峡峰并庄床弃弑弥弯当彦径怜恋恒悦惧惨戯托抛担挟掴携数断无旧昵昼晋晒机条来枢栖档桧梦梼椁椢楼横欧残殴气没泪洒浅涛渊温湾湿滞潜潴灯炉点烟状犹独狭猪猫献瑶瓮画畴疱痒痴盖盗眦砺碍礼祢祷禀禄禅秘称税窃笋筝箪粤粮粽网群耻肴胆脉脚脱芦苧茎莅莱葱蒋薮蘖虚虱蚕蛎蛮蝉装触誉践踪躯辞迩迹遥陦随隶静韵麦麸麹麺黄";

/// Japanese and Korean text also holds characters the tables would rewrite
/// (会 → 會). A Chinese sentence that quotes a word or two still converts, but
/// beside kana it has to show a character Japanese does not have (这, 说):
/// 東京大学の学生 has six ideographs to one kana.
fn is_mostly_chinese(text: &str) -> bool {
  let (mut han, mut foreign) = (0usize, 0usize);
  let kana = |c: char| matches!(c as u32, 0x3041..=0x30FA | 0x31F0..=0x31FF | 0xFF66..=0xFF9D);
  if text.chars().any(kana) {
    let (simplified, _) = script_marks();
    if !text.chars().any(|c| simplified.contains(&c) && !SHARED_WITH_JAPANESE.contains(c)) {
      return false;
    }
  }
  for c in text.chars() {
    match c as u32 {
      0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0x20000..=0x323AF => han += 1,
      0x3041..=0x30FA | 0x31F0..=0x31FF | 0xFF66..=0xFF9D | 0x1100..=0x11FF | 0x3131..=0x318E | 0xAC00..=0xD7A3 => {
        foreign += 1
      }
      _ => {}
    }
  }
  han > 0 && foreign * 4 < han
}

fn converter(script: Script) -> Option<&'static OpenCC> {
  static TAIWAN: OnceLock<Option<OpenCC>> = OnceLock::new();
  static HONG_KONG: OnceLock<Option<OpenCC>> = OnceLock::new();
  let (cell, config) = match script {
    Script::Simplified => return None,
    Script::Taiwan => (&TAIWAN, BuiltinConfig::S2tw),
    Script::HongKong => (&HONG_KONG, BuiltinConfig::S2hk),
  };
  cell
    .get_or_init(|| {
      OpenCC::from_config(config)
        .map_err(|error| log::error!("chinese script tables failed to load: {error}"))
        .ok()
    })
    .as_ref()
}

/// Characters the tables rewrite on their own although Traditional text uses
/// them too (台, 干, 后): the entries of OpenCC's STCharacters.txt that list
/// themselves as a later candidate. They say nothing about the script.
const IN_BOTH_SCRIPTS: &str = "熏淀郁适雇采里辟荐胜苹虫跖腊腌范蚝蝎蜡膻准几凶厂厘划占台叶吁吃后帘岩岳党夸咨咸尸唇干广征确种筑皂挂涂涌杠杰极游据斗愿朴柜万丑丰伙于云亘仆价余佣㐹";

/// Traditional characters that Simplified text keeps in some words (乾隆, 慰藉,
/// 瞭望, 宫商角徵羽).
const KEPT_IN_SIMPLIFIED: &str = "乾藉瞭徵著覆";

/// The characters only Simplified text has, and those only Traditional text has.
fn script_marks() -> &'static (HashSet<char>, HashSet<char>) {
  static MARKS: OnceLock<(HashSet<char>, HashSet<char>)> = OnceLock::new();
  MARKS.get_or_init(|| {
    let (Ok(to_traditional), Ok(to_simplified)) =
      (OpenCC::from_config(BuiltinConfig::S2t), OpenCC::from_config(BuiltinConfig::T2s))
    else {
      return Default::default();
    };
    let convert = |converter: &OpenCC, c: char| converter.convert(c.encode_utf8(&mut [0; 4])).chars().next();
    let (mut simplified, mut traditional) = (HashSet::new(), HashSet::new());
    for c in (0x3400u32..=0x9FFF).filter_map(char::from_u32) {
      match convert(&to_traditional, c) {
        Some(converted) if converted != c && !IN_BOTH_SCRIPTS.contains(c) => {
          simplified.insert(c);
          traditional.insert(converted);
        }
        _ => {}
      }
      // Also 萬, 裡 and 後, whose Simplified side is in IN_BOTH_SCRIPTS.
      if !KEPT_IN_SIMPLIFIED.contains(c) && convert(&to_simplified, c).is_some_and(|converted| converted != c) {
        traditional.insert(c);
      }
    }
    (simplified, traditional)
  })
}

/// The majority decides, for text that quotes the other script.
fn is_already_traditional(text: &str) -> bool {
  let (simplified, traditional) = script_marks();
  let count = |marks: &HashSet<char>| text.chars().filter(|c| marks.contains(c)).count();
  let found = count(traditional);
  found > 0 && found >= count(simplified)
}

pub fn convert(text: &str, script: Script) -> String {
  if script == Script::Simplified || !is_mostly_chinese(text) {
    return text.to_string();
  }
  let Some(converter) = converter(script) else {
    return text.to_string();
  };
  let everyday = if script == Script::Taiwan { everyday_taiwan } else { everyday_hong_kong };
  if is_already_traditional(text) {
    return text.chars().map(everyday).collect();
  }
  converter.convert(text).chars().map(everyday).collect()
}

/// Two strings of the same length: each character of the first is searched as
/// the one at its place in the second. History keeps text as it was inserted,
/// so it holds both scripts once the setting has changed.
pub fn search_fold() -> &'static (String, String) {
  static FOLD: OnceLock<(String, String)> = OnceLock::new();
  FOLD.get_or_init(|| {
    let Ok(converter) = OpenCC::from_config(BuiltinConfig::T2s) else {
      return Default::default();
    };
    (0x3400u32..=0x9FFF)
      .filter_map(char::from_u32)
      .filter_map(|c| {
        let folded = match c {
          // Pairs the converter writes by phrase (答复 → 答覆) or by region,
          // which its table of single characters does not bring together.
          '著' => '着',
          '帳' | '帐' => '账',
          '麼' | '幺' => '么',
          '乾' => '干',
          '覆' => '复',
          '藉' => '借',
          '揹' => '背',
          '瞭' => '了',
          '餘' | '馀' => '余',
          '像' => '象',
          '俱' => '具',
          '彷' => '仿',
          '諮' | '谘' => '咨',
          '託' | '讬' => '托',
          // 鍊 is both 链 (拉鍊) and 炼 (鍛鍊), so all of them meet in one.
          '鍊' | '煉' | '炼' => '链',
          '枱' => '台',
          '敍' => '叙',
          '伕' => '夫',
          '鎗' => '枪',
          '甦' => '苏',
          '甯' => '宁',
          '薰' => '熏',
          _ => converter.convert(c.encode_utf8(&mut [0; 4])).chars().next()?,
        };
        (folded != c).then_some((c, folded))
      })
      .unzip()
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn converts_characters_by_context_and_keeps_the_words() {
    for (input, taiwan, hong_kong) in [
      ("我的头发很干，干脆去理发店吧。", "我的頭髮很乾，乾脆去理髮店吧。", "我的頭髮很乾，乾脆去理髮店吧。"),
      ("皇后在后面，里面有几只猫。", "皇后在後面，裡面有幾隻貓。", "皇后在後面，裏面有幾隻貓。"),
      ("他说台湾的软体，一台电脑。", "他說台灣的軟體，一台電腦。", "他說台灣的軟體，一台電腦。"),
      ("通过审核，把文件发到群里。", "通過審核，把文件發到群裡。", "通過審核，把文件發到群裏。"),
      ("账户里没钱，吃面，看着。", "帳戶裡沒錢，吃麵，看著。", "賬戶裏沒錢，吃麵，看着。"),
    ] {
      assert_eq!(convert(input, Script::Taiwan), taiwan);
      assert_eq!(convert(input, Script::HongKong), hong_kong);
      assert_eq!(convert(input, Script::Simplified), input);
    }
  }

  #[test]
  fn converting_twice_changes_nothing() {
    let every_ideograph: Vec<String> = (0x4E00u32..=0x9FFF).filter_map(char::from_u32).map(String::from).collect();
    for script in [Script::Taiwan, Script::HongKong] {
      let unstable: Vec<&String> = every_ideograph
        .iter()
        .filter(|text| {
          let once = convert(text, script);
          convert(&once, script) != once
        })
        .collect();
      assert!(unstable.is_empty(), "{script:?} {unstable:?}");
      let text = convert("他能干，干扰很多，后来公里数也算错了。", script);
      assert!(text.contains("能幹，干擾很多，後來公里"), "{text}");
      assert_eq!(convert(&text, script), text);
    }
  }

  #[test]
  fn everyday_taiwan_forms_do_not_look_simplified_on_a_second_pass() {
    for input in [
      "台北有干扰", "台湾干扰", "台风后干扰", "后台干扰", "那只台灯", "台面上的干扰",
      // Nothing here is a character only one script has, except 萬 and 幾.
      "今天晴空万里", "我住在万里", "走了几里", "咸丰", "没关系，杰里米",
    ] {
      for script in [Script::Taiwan, Script::HongKong] {
        let once = convert(input, script);
        assert_eq!(convert(&once, script), once, "{input} {script:?}");
      }
    }
  }

  #[test]
  fn simplified_words_with_a_traditional_character_still_convert() {
    assert_eq!(convert("乾隆年间", Script::Taiwan), "乾隆年間");
    assert_eq!(convert("乾坤一掷", Script::Taiwan), "乾坤一擲");
  }

  #[test]
  fn japanese_names_with_little_kana_are_left_alone() {
    for text in ["日本の株式会社", "東京大学の学生", "国会の会議", "机の写真", "予約番号の変更", "お台場"] {
      assert_eq!(convert(text, Script::Taiwan), text);
      assert_eq!(convert(text, Script::HongKong), text);
    }
    assert_eq!(convert("我在学の这个用法", Script::Taiwan), "我在學の這個用法");
    let mut config = crate::settings::AppConfig {
      chinese_script: "taiwan".into(),
      language: "ja".into(),
      provider: "openrouter".into(),
      ..Default::default()
    };
    assert_eq!(from_config(&config), Script::Simplified);
    // Qwen on this computer detects the language itself and ignores the setting.
    config.provider = crate::local_asr::LOCAL_PROVIDER.into();
    config.model = crate::local_asr::QWEN_MODEL_ID.into();
    assert_eq!(from_config(&config), Script::Taiwan);
    config.model = crate::local_asr::NEMOTRON_MODEL_ID.into();
    assert_eq!(from_config(&config), Script::Simplified);
    config.language = "auto".into();
    assert_eq!(from_config(&config), Script::Taiwan);
  }

  #[test]
  fn other_languages_are_left_alone() {
    for text in [
      "明日の会議は国会の近くで三時からです。",
      "내일 회의는 네 시입니다.",
      "Let's ship Claude Code on Friday.",
      "",
    ] {
      assert_eq!(convert(text, Script::Taiwan), text);
    }
    assert_eq!(convert("这个词日语叫カメラ，中文说的是照相机", Script::Taiwan), "這個詞日語叫カメラ，中文說的是照相機");
    assert_eq!(convert("用Claude Code写代码 v1.2", Script::Taiwan), "用Claude Code寫代碼 v1.2");
  }

  fn locales(tags: &[&str]) -> Vec<String> {
    tags.iter().map(|tag| tag.to_string()).collect()
  }

  #[test]
  fn auto_follows_the_interface_then_the_system() {
    for (ui, system, expected) in [
      ("auto", vec!["zh-Hant-TW", "en-US"], Script::Taiwan),
      ("auto", vec!["zh-TW"], Script::Taiwan),
      ("auto", vec!["zh_TW.UTF-8"], Script::Taiwan),
      ("auto", vec!["zh-Hant-AU"], Script::Taiwan),
      ("auto", vec!["zh-Hant-HK"], Script::HongKong),
      ("auto", vec!["zh-MO"], Script::HongKong),
      ("auto", vec!["yue-Hant-HK"], Script::HongKong),
      ("auto", vec!["yue-Hant"], Script::HongKong),
      ("auto", vec!["en-AU", "zh-Hans-AU"], Script::Simplified),
      ("auto", vec!["zh-Hans-HK"], Script::Simplified),
      ("auto", vec!["zh-CN", "zh-TW"], Script::Simplified),
      ("en", vec!["en-US", "zh-Hant-TW"], Script::Taiwan),
      ("auto", vec!["en-US"], Script::Simplified),
      // "zh" is what configs saved before the Traditional interface hold.
      ("zh", vec!["zh-Hant-TW"], Script::Simplified),
      ("zh-Hant", vec!["en-US"], Script::Taiwan),
      ("zh-Hant", vec!["zh-Hant-HK"], Script::HongKong),
      ("zh-Hant", vec!["zh-Hans-CN"], Script::Taiwan),
    ] {
      let signals = Signals { locales: locales(&system), ..Default::default() };
      assert_eq!(resolve("auto", ui, &signals), expected, "{ui} {system:?}");
    }
  }

  #[test]
  fn an_english_system_is_judged_by_keyboards_then_region() {
    use Script::*;
    for (keyboards, region, expected) in [
      (vec!["en", "zh-Hant"], "US", Taiwan),
      (vec!["en", "zh-Hant"], "HK", HongKong),
      (vec!["en", "yue-Hant"], "AU", HongKong),
      (vec!["zh-Hant", "yue-Hant"], "AU", HongKong),
      (vec!["zh-TW"], "US", Taiwan),
      // A Pinyin keyboard outranks living in Hong Kong.
      (vec!["en", "zh-Hans"], "HK", Simplified),
      (vec!["zh-Hans", "zh-Hant"], "AU", Simplified),
      (vec!["zh-Hans", "zh-Hant"], "TW", Taiwan),
      (vec!["en"], "TW", Taiwan),
      (vec!["en"], "MO", HongKong),
      (vec!["en", "ja"], "JP", Simplified),
    ] {
      let signals = |system: &[&str]| Signals {
        locales: locales(system),
        keyboards: locales(&keyboards),
        region: Some(region.into()),
      };
      assert_eq!(resolve("auto", "auto", &signals(&["en-US"])), expected, "{keyboards:?} {region}");
      // A Chinese system or interface language still decides first.
      assert_eq!(resolve("auto", "auto", &signals(&["en-US", "zh-Hans-CN"])), Simplified);
      assert_eq!(resolve("auto", "zh", &signals(&["en-US"])), Simplified);
    }
  }

  #[test]
  fn regions_and_windows_input_languages_are_read() {
    for (tag, region) in [
      ("en-HK", Some("HK")),
      ("zh-Hant-TW", Some("TW")),
      ("en_TW.UTF-8", Some("TW")),
      ("en", None),
      ("C.UTF-8", None),
    ] {
      assert_eq!(region_of_locale(tag).as_deref(), region, "{tag}");
    }
    assert_eq!(tag_of_langid(0x0404).and_then(script_of_locale), Some(Script::Taiwan));
    assert_eq!(tag_of_langid(0x0C04).and_then(script_of_locale), Some(Script::HongKong));
    assert_eq!(tag_of_langid(0x0804).and_then(script_of_locale), Some(Script::Simplified));
    assert_eq!(tag_of_langid(0x0409), None);
  }

  #[test]
  fn search_folds_both_scripts_to_the_same_text() {
    let (from, to) = search_fold();
    assert_eq!(from.chars().count(), to.chars().count());
    assert!(from.chars().count() > 2000);
    let map: std::collections::HashMap<char, char> = from.chars().zip(to.chars()).collect();
    let fold = |text: &str| text.chars().map(|c| *map.get(&c).unwrap_or(&c)).collect::<String>();
    for text in [
      "我们下周复习一下，然后回复邮件。",
      "头发很干，干脆去理发店，里面有几只猫。",
      "账户里没钱，看着面条，什么都没有。",
      "台湾的软体，说明启用后台。",
      "他的著作在帐篷里，一群人来了。",
      "想象一下，仿佛借口都用完了，请尽快答复，其余的家具咨询一下。",
      "锻炼身体，拉链坏了，柜台在哪里，叙述一下。",
    ] {
      for script in [Script::Taiwan, Script::HongKong] {
        assert_eq!(fold(&convert(text, script)), fold(text), "{script:?}");
      }
    }
  }

  #[test]
  fn an_explicit_choice_wins() {
    let system = Signals { locales: locales(&["zh-Hant-TW"]), ..Default::default() };
    assert_eq!(resolve("simplified", "zh-Hant", &system), Script::Simplified);
    assert_eq!(resolve("hongkong", "zh", &system), Script::HongKong);
    assert_eq!(resolve("taiwan", "en", &Signals::default()), Script::Taiwan);
    assert_eq!(resolve("nonsense", "en", &system), Script::Taiwan);
  }
}
