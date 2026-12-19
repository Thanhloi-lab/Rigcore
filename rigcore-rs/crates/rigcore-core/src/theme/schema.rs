use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CropRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Serialize for CropRect {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{}, {}, {}, {}", self.x, self.y, self.width, self.height))
    }
}

impl<'de> Deserialize<'de> for CropRect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Helper {
            Str(String),
            Obj {
                #[serde(alias = "X", default)]
                x: i32,
                #[serde(alias = "Y", default)]
                y: i32,
                #[serde(alias = "Width", default)]
                width: i32,
                #[serde(alias = "Height", default)]
                height: i32,
            },
        }

        match Helper::deserialize(deserializer)? {
            Helper::Str(s) => {
                let parts: Vec<i32> = s
                    .split(',')
                    .filter_map(|p| p.trim().parse::<i32>().ok())
                    .collect();
                if parts.len() == 4 {
                    Ok(Self {
                        x: parts[0],
                        y: parts[1],
                        width: parts[2],
                        height: parts[3],
                    })
                } else {
                    Ok(Self::default())
                }
            }
            Helper::Obj { x, y, width, height } => Ok(Self { x, y, width, height }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DisplayTextInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub left: f64,
    #[serde(default)]
    pub top: f64,
    #[serde(default)]
    pub z_index: i32,
    #[serde(default)]
    pub text_type: String,
    #[serde(default)]
    pub text: String,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default = "default_font")]
    pub font_name: String,
    #[serde(default = "default_font_size")]
    pub font_size: f64,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub display_potion: i32,
    #[serde(default = "default_true")]
    pub is_show_title: bool,
}

fn default_color() -> String {
    "White".to_string()
}

fn default_font() -> String {
    "Segoe UI".to_string()
}

fn default_font_size() -> f64 {
    28.0
}

fn default_true() -> bool {
    true
}

impl Default for DisplayTextInfo {
    fn default() -> Self {
        Self {
            id: format!("{:x}", std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)),
            left: 40.0,
            top: 40.0,
            z_index: 1,
            text_type: "CPUTemp".to_string(),
            text: "CPU: ".to_string(),
            color: default_color(),
            font_name: default_font(),
            font_size: 32.0,
            bold: true,
            italic: false,
            underline: false,
            display_potion: 0,
            is_show_title: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DisplayImageInfo {
    #[serde(default)]
    pub left: f64,
    #[serde(default)]
    pub top: f64,
    #[serde(default)]
    pub z_index: i32,
    #[serde(default)]
    pub image_file_name: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default = "default_img_dim")]
    pub width: f64,
    #[serde(default = "default_img_dim")]
    pub height: f64,
}

fn default_img_dim() -> f64 {
    60.0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TouchPoint {
    #[serde(default)]
    pub t_p_type: i32,
    #[serde(default)]
    pub icon_path: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub x1: i32,
    #[serde(default)]
    pub x2: i32,
    #[serde(default)]
    pub y1: i32,
    #[serde(default)]
    pub y2: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SchemeConfig {
    #[serde(default = "default_true")]
    pub is_default: bool,
    #[serde(default)]
    pub r#type: i32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub width: Option<f64>,
    #[serde(default)]
    pub height: Option<f64>,
    #[serde(default)]
    pub fill_mode: i32,
    #[serde(default)]
    pub crop_area: CropRect,
    #[serde(default)]
    pub thumbnail_image_data: Option<String>,
    #[serde(default)]
    pub display_direction: i32,
    #[serde(default)]
    pub font_direction: i32,
    #[serde(default)]
    pub background_image: Option<String>,
    #[serde(default)]
    pub background_video_file: Option<String>,
    #[serde(default)]
    pub original_b_g_path: Option<String>,
    #[serde(default)]
    pub display_texts: Vec<DisplayTextInfo>,
    #[serde(default)]
    pub display_images: Vec<DisplayImageInfo>,
    #[serde(default)]
    pub touch_points: Vec<TouchPoint>,
    #[serde(default)]
    pub shut_down_cancel_point: Option<TouchPoint>,
    #[serde(default)]
    pub is_touch: i32,
    #[serde(default)]
    pub is_app: i32,
    #[serde(default)]
    pub isup: bool,
}

impl Default for SchemeConfig {
    fn default() -> Self {
        Self {
            is_default: true,
            r#type: 0,
            name: "CustomTheme".to_string(),
            width: Some(1920.0),
            height: Some(462.0),
            fill_mode: 0,
            crop_area: CropRect::default(),
            thumbnail_image_data: None,
            display_direction: 0,
            font_direction: 0,
            background_image: None,
            background_video_file: None,
            original_b_g_path: None,
            display_texts: Vec::new(),
            display_images: Vec::new(),
            touch_points: Vec::new(),
            shut_down_cancel_point: None,
            is_touch: 0,
            is_app: 0,
            isup: false,
        }
    }
}

impl SchemeConfig {
    /// Parse JSON string, automatically stripping UTF-8 BOM (`\u{feff}`) used by Jonsbo files.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        let stripped = raw.trim_start_matches('\u{feff}').trim();
        serde_json::from_str(stripped)
    }

    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}
