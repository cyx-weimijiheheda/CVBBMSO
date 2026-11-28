use std::io::Cursor;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use calamine::{DataRef, Reader, SheetType, Xlsx, XlsxError};
use cvbbmso_domain::{AdminOperation, MAX_STUDENT_ENROLLMENTS_PER_IMPORT};
use serde_json::json;
use uuid::Uuid;
use zip::ZipArchive;

use super::{AdminError, Hub, execute};

pub(super) const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_XLSX_UNCOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;

pub(super) enum Error {
    Admin(AdminError),
    Unreadable,
    Header(String),
    Number(String, u64),
    Empty,
    TooLarge,
    TooMany,
    Format,
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code, sheet, row) = match self {
            Self::Admin(error) => return error.into_response(),
            Self::Unreadable => (
                StatusCode::BAD_REQUEST,
                "ROSTER_FILE_UNREADABLE",
                None,
                None,
            ),
            Self::Header(sheet) => (
                StatusCode::BAD_REQUEST,
                "ROSTER_FILE_HEADER",
                Some(sheet),
                Some(1),
            ),
            Self::Number(sheet, row) => (
                StatusCode::BAD_REQUEST,
                "ROSTER_FILE_NUMBER",
                Some(sheet),
                Some(row),
            ),
            Self::Empty => (StatusCode::BAD_REQUEST, "ROSTER_FILE_EMPTY", None, None),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "BODY_TOO_LARGE", None, None),
            Self::TooMany => (StatusCode::BAD_REQUEST, "ROSTER_FILE_TOO_MANY", None, None),
            Self::Format => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "ROSTER_FILE_FORMAT",
                None,
                None,
            ),
        };
        (
            status,
            Json(json!({ "code": code, "sheet": sheet, "row": row })),
        )
            .into_response()
    }
}

pub(super) async fn import(
    State(hub): State<Hub>,
    Path((exam_id, format)): Path<(Uuid, String)>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Error> {
    let read = match format.as_str() {
        "csv" => read_csv,
        "xlsx" => read_xlsx,
        _ => return Err(Error::Format),
    };
    let bytes = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Error::TooLarge
        } else {
            Error::Unreadable
        }
    })?;
    let student_numbers = tokio::task::spawn_blocking(move || read(&bytes))
        .await
        .map_err(|_| Error::Admin(AdminError::INTERNAL))??;
    if student_numbers.is_empty() {
        return Err(Error::Empty);
    }
    execute(
        &hub,
        AdminOperation::StudentEnrollmentsImport {
            exam_id,
            student_numbers,
        },
    )
    .await
    .map_err(Error::Admin)
}

fn push_number(numbers: &mut Vec<String>, value: &str, sheet: &str, row: u64) -> Result<(), Error> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    if value.len() > 20 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::Number(sheet.to_owned(), row));
    }
    if numbers.len() == MAX_STUDENT_ENROLLMENTS_PER_IMPORT {
        return Err(Error::TooMany);
    }
    numbers.push(value.to_owned());
    Ok(())
}

fn read_csv(bytes: &[u8]) -> Result<Vec<String>, Error> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let header = reader.headers().map_err(|_| Error::Unreadable)?;
    let mut columns = header
        .iter()
        .enumerate()
        .filter(|(_, field)| *field == "学号");
    let (Some((column, _)), None) = (columns.next(), columns.next()) else {
        return Err(Error::Header(String::new()));
    };
    let mut numbers = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|_| Error::Unreadable)?;
        let row = record
            .position()
            .map_or(0, |position| position.record() + 1);
        push_number(&mut numbers, &record[column], "", row)?;
    }
    Ok(numbers)
}

fn read_xlsx(bytes: &[u8]) -> Result<Vec<String>, Error> {
    let archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| Error::Unreadable)?;
    if archive
        .decompressed_size()
        .is_none_or(|size| size > u128::from(MAX_XLSX_UNCOMPRESSED_BYTES))
    {
        return Err(Error::TooLarge);
    }
    let mut book: Xlsx<_> =
        Reader::new(archive.into_inner()).map_err(|_: XlsxError| Error::Unreadable)?;
    let sheets: Vec<_> = book
        .sheets_metadata()
        .iter()
        .filter(|sheet| sheet.typ == SheetType::WorkSheet)
        .map(|sheet| sheet.name.clone())
        .collect();
    let mut numbers = Vec::new();
    for sheet in sheets {
        let mut cells = book
            .worksheet_cells_reader(&sheet)
            .map_err(|_| Error::Unreadable)?;
        let mut column = None;
        let mut has_content = false;
        while let Some(cell) = cells
            .next_cell_with_formula_metadata()
            .map_err(|_| Error::Unreadable)?
        {
            let (row, col) = cell.pos;
            let line = u64::from(row) + 1;
            let text = match &cell.value {
                DataRef::String(text) => Some(text.trim()),
                DataRef::SharedString(text) => Some(text.trim()),
                DataRef::Empty => Some(""),
                _ => None,
            };
            if text == Some("") && cell.formula.is_none() {
                continue;
            }
            has_content = true;
            if row == 0 {
                if text == Some("学号") && cell.formula.is_none() && column.replace(col).is_some()
                {
                    return Err(Error::Header(sheet));
                }
                continue;
            }
            let roster_col = column.ok_or_else(|| Error::Header(sheet.clone()))?;
            if col != roster_col {
                continue;
            }
            if cell.formula.is_some() {
                return Err(Error::Number(sheet, line));
            }
            match cell.value {
                DataRef::Int(value) if (0..=999_999_999_999_999).contains(&value) => {
                    push_number(&mut numbers, &value.to_string(), &sheet, line)?;
                }
                // Excel numeric cells preserve only 15 significant decimal digits.
                DataRef::Float(value) if (0.0..1e15).contains(&value) && value.fract() == 0.0 => {
                    push_number(&mut numbers, &format!("{value:.0}"), &sheet, line)?;
                }
                _ => push_number(
                    &mut numbers,
                    text.ok_or_else(|| Error::Number(sheet.clone(), line))?,
                    &sheet,
                    line,
                )?,
            }
        }
        if has_content && column.is_none() {
            return Err(Error::Header(sheet));
        }
    }
    Ok(numbers)
}
