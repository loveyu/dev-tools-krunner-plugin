//! 媒体识别结果解析器：负责解析 Tesseract TSV 与 ZBar XML/文本输出。

use std::collections::HashSet;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrResult {
    pub full_text: String,
    pub average_confidence: f64,
    pub words: Vec<OcrWord>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrWord {
    pub text: String,
    pub confidence: f64,
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    #[serde(skip)]
    line_key: (u32, u32, u32, u32),
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarcodeResult {
    pub codes: Vec<DetectedCode>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedCode {
    pub code_type: String,
    pub data: String,
}

pub fn parse_tesseract_tsv(tsv: &[u8], minimum_confidence: f64) -> Result<OcrResult, String> {
    let text = std::str::from_utf8(tsv)
        .map_err(|error| format!("Tesseract returned invalid UTF-8: {error}"))?;
    let mut words = Vec::new();
    for line in text.lines().skip(1) {
        let columns: Vec<&str> = line.splitn(12, '\t').collect();
        if columns.len() != 12 || columns[0] != "5" {
            continue;
        }
        let word_text = columns[11].trim();
        if word_text.is_empty() {
            continue;
        }
        let confidence = parse_column::<f64>(&columns, 10, "confidence")?;
        if confidence < minimum_confidence || confidence < 0.0 {
            continue;
        }
        words.push(OcrWord {
            text: word_text.to_owned(),
            confidence,
            left: parse_column(&columns, 6, "left")?,
            top: parse_column(&columns, 7, "top")?,
            width: parse_column(&columns, 8, "width")?,
            height: parse_column(&columns, 9, "height")?,
            line_key: (
                parse_column(&columns, 1, "page")?,
                parse_column(&columns, 2, "block")?,
                parse_column(&columns, 3, "paragraph")?,
                parse_column(&columns, 4, "line")?,
            ),
        });
    }
    let average_confidence = if words.is_empty() {
        0.0
    } else {
        words.iter().map(|word| word.confidence).sum::<f64>() / words.len() as f64
    };
    let mut lines = Vec::<String>::new();
    for (index, word) in words.iter().enumerate() {
        let starts_new_line = index == 0 || words[index - 1].line_key != word.line_key;
        if starts_new_line {
            lines.push(word.text.clone());
        } else if let Some(line) = lines.last_mut() {
            line.push(' ');
            line.push_str(&word.text);
        }
    }
    Ok(OcrResult {
        full_text: lines.join("\n"),
        average_confidence,
        words,
    })
}

fn parse_column<T>(columns: &[&str], index: usize, name: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    columns[index]
        .parse::<T>()
        .map_err(|error| format!("invalid Tesseract {name}: {error}"))
}

pub fn parse_zbar_output(output: &[u8]) -> Result<BarcodeResult, String> {
    let output = std::str::from_utf8(output)
        .map_err(|error| format!("ZBar returned invalid UTF-8: {error}"))?;
    if output.contains("<barcodes") {
        return Ok(parse_zbar_xml(output));
    }
    let mut seen = HashSet::new();
    let mut codes = Vec::new();
    for line in output.lines() {
        let Some((code_type, data)) = line.split_once(':') else {
            continue;
        };
        let item = DetectedCode {
            code_type: code_type.trim().to_owned(),
            data: data.to_owned(),
        };
        if !item.code_type.is_empty()
            && !item.data.is_empty()
            && seen.insert((item.code_type.clone(), item.data.clone()))
        {
            codes.push(item);
        }
    }
    Ok(BarcodeResult { codes })
}

/// 解析 `zbarimg --xml` 输出的 `<symbol type='...'><data>...</data></symbol>`，
/// 跳过 `<![CDATA[...]]>` 区间查找闭合标签，无损保留含换行、冒号或字面 `</symbol>` 的二维码内容。
fn parse_zbar_xml(xml: &str) -> BarcodeResult {
    let mut seen = HashSet::new();
    let mut codes = Vec::new();
    let mut rest = xml;
    while let Some(symbol_start) = rest.find("<symbol") {
        let after_symbol = &rest[symbol_start..];
        let Some(tag_end) = after_symbol.find('>') else {
            break;
        };
        let header = &after_symbol[..tag_end];
        let after_open = &after_symbol[tag_end + 1..];
        let Some(relative_close) = find_outside_cdata(after_open, "</symbol>") else {
            break;
        };
        let body = &after_open[..relative_close];
        rest = &after_open[relative_close + "</symbol>".len()..];

        let Some(code_type) = extract_xml_attr(header, "type") else {
            continue;
        };
        let Some(data_start) = body.find("<data") else {
            continue;
        };
        let after_data = &body[data_start..];
        let Some(data_tag_end) = after_data.find('>') else {
            continue;
        };
        let data_header = &after_data[..data_tag_end];
        let after_data_open = &after_data[data_tag_end + 1..];
        let Some(data_close) = find_outside_cdata(after_data_open, "</data>") else {
            continue;
        };
        let raw_content = &after_data_open[..data_close];
        let mut data = extract_xml_text(raw_content);
        if extract_xml_attr(data_header, "format").as_deref() == Some("base64") {
            let compact: String = data.chars().filter(|ch| !ch.is_whitespace()).collect();
            if let Ok(decoded) = STANDARD.decode(compact) {
                data = String::from_utf8_lossy(&decoded).into_owned();
            }
        }
        let code_type = code_type.trim().to_owned();
        if !code_type.is_empty()
            && !data.is_empty()
            && seen.insert((code_type.clone(), data.clone()))
        {
            codes.push(DetectedCode { code_type, data });
        }
    }
    BarcodeResult { codes }
}

/// 在跳过 `<![CDATA[...]]>` 内容块的前提下查找目标子串位置。
fn find_outside_cdata(haystack: &str, needle: &str) -> Option<usize> {
    let mut offset = 0;
    while offset < haystack.len() {
        let slice = &haystack[offset..];
        let next_needle = slice.find(needle);
        let next_cdata = slice.find("<![CDATA[");
        match (next_needle, next_cdata) {
            (Some(n), Some(c)) if c < n => {
                let after_open = offset + c + "<![CDATA[".len();
                let close = haystack[after_open..].find("]]>")?;
                offset = after_open + close + "]]>".len();
            }
            (Some(n), _) => return Some(offset + n),
            (None, _) => return None,
        }
    }
    None
}

fn extract_xml_attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['\'', '"'] {
        let needle = format!("{name}={quote}");
        let mut search_from = 0;
        while let Some(pos) = tag[search_from..].find(&needle) {
            let abs = search_from + pos;
            let preceded_by_ws = abs > 0
                && tag[..abs]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            if preceded_by_ws {
                let value_start = abs + needle.len();
                if let Some(end) = tag[value_start..].find(quote) {
                    return Some(unescape_xml_entities(&tag[value_start..value_start + end]));
                }
            }
            search_from = abs + needle.len();
        }
    }
    None
}

fn extract_xml_text(raw: &str) -> String {
    if !raw.contains("<![CDATA[") {
        return unescape_xml_entities(raw);
    }
    let mut output = String::new();
    let mut rest = raw;
    while let Some(cdata_start) = rest.find("<![CDATA[") {
        output.push_str(&unescape_xml_entities(&rest[..cdata_start]));
        let after = &rest[cdata_start + "<![CDATA[".len()..];
        if let Some(cdata_end) = after.find("]]>") {
            output.push_str(&after[..cdata_end]);
            rest = &after[cdata_end + "]]>".len()..];
        } else {
            output.push_str(after);
            rest = "";
            break;
        }
    }
    output.push_str(&unescape_xml_entities(rest));
    output
}

fn unescape_xml_entities(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tesseract_words_and_rebuilds_lines() {
        let tsv = b"level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t10\t20\t30\t12\t95.5\tHello\n\
5\t1\t1\t1\t1\t2\t45\t20\t40\t12\t84.5\tWorld\n\
5\t1\t1\t1\t2\t1\t10\t40\t50\t12\t40.0\tLow\n\
5\t1\t1\t1\t2\t2\t65\t40\t50\t12\t90.0\tLine2\n";
        let result = parse_tesseract_tsv(tsv, 50.0).expect("TSV 应可解析");

        assert_eq!(result.full_text, "Hello World\nLine2");
        assert_eq!(result.words.len(), 3);
        assert!((result.average_confidence - 90.0).abs() < 0.01);
    }

    #[test]
    fn parses_and_deduplicates_zbar_output() {
        let result = parse_zbar_output(
            b"QR-Code:https://example.com:a\nCODE-128:1234\nQR-Code:https://example.com:a\n",
        )
        .expect("ZBar 输出应可解析");

        assert_eq!(
            result.codes,
            vec![
                DetectedCode {
                    code_type: "QR-Code".to_owned(),
                    data: "https://example.com:a".to_owned(),
                },
                DetectedCode {
                    code_type: "CODE-128".to_owned(),
                    data: "1234".to_owned(),
                }
            ]
        );
    }

    #[test]
    fn parses_multiline_zbar_xml_including_literal_closing_tags_in_cdata() {
        let xml = br#"<barcodes xmlns='http://zbar.sourceforge.net/2008/barcode'>
<source href='/tmp/qr.png'>
<index num='0'>
<symbol type='QR-Code' quality='1'><data><![CDATA[BEGIN:VCARD
VERSION:3.0
FN:Alice & Bob </symbol></data>
END:VCARD]]></data></symbol>
</index>
</source>
</barcodes>"#;
        let result = parse_zbar_output(xml).expect("CDATA 内含闭合标签的多行 XML 应无损解析");
        assert_eq!(
            result.codes,
            vec![DetectedCode {
                code_type: "QR-Code".to_owned(),
                data: "BEGIN:VCARD\nVERSION:3.0\nFN:Alice & Bob </symbol></data>\nEND:VCARD"
                    .to_owned(),
            }]
        );
    }
}
