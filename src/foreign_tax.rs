//! What Form 144, the quarterly statement of tax deducted from payments abroad,
//! asks for beyond the tax itself. The codes are those of its published layout.
use crate::sharing::Cached as _;
use crate::{Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["foreign_parties"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS foreign_parties(
            ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            status TEXT NOT NULL,
            opted_out INTEGER NOT NULL CHECK(opted_out IN (0, 1)),
            tax_id TEXT NOT NULL
        );",
    )?;
    for (column, kind) in [
        ("nature", "INTEGER"),
        ("treaty", "INTEGER NOT NULL DEFAULT 0"),
        ("grossed_up", "INTEGER NOT NULL DEFAULT 0"),
        ("remittance", "TEXT NOT NULL DEFAULT ''"),
    ] {
        let known: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tds_entries') WHERE name = ?1)",
            [column],
            |r| r.get(0),
        )?;
        if !known {
            conn.execute_batch(&format!(
                "ALTER TABLE tds_entries ADD COLUMN {column} {kind};"
            ))?;
        }
    }
    Ok(())
}

/// Kinds of people and firms, with their codes.
pub const STATUSES: &[(&str, &str)] = &[
    ("company", "1"),
    ("individual", "2"),
    ("undivided-family", "3"),
    ("association", "4"),
    ("association-of-companies", "5"),
    ("cooperative", "6"),
    ("firm", "7"),
    ("body-of-individuals", "8"),
    ("artificial-person", "9"),
    ("other", "10"),
];

/// Kinds of payments, with their codes.
const NATURES: &[(&str, i64)] = &[
    ("dividend", 16),
    ("technical-fees", 21),
    ("interest", 27),
    ("investment-income", 28),
    ("royalty", 49),
    ("other", 99),
];

/// A party outside India. The country and address are on its ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForeignParty {
    /// One of STATUSES, or empty to go by the PAN.
    pub status: String,
    /// Opted out of the usual tax regime.
    pub opted_out: bool,
    /// Tax number in its own country.
    pub tax_id: String,
}

/// What a deduction on a payment abroad has besides the tax.
#[derive(Debug, Clone, Default)]
pub struct ForeignPayment {
    pub nature: Option<i64>,
    /// Rate of a tax treaty, in thousandths of a percent.
    pub treaty_rate: Option<i64>,
    /// The payer bears the tax, and the amount includes it.
    pub grossed_up: bool,
    /// Acknowledgement of the remittance form.
    pub remittance: String,
}

/// Section codes for payments to people abroad only.
pub(crate) fn abroad(code: &str) -> bool {
    matches!(code.parse::<u16>(), Ok(1039..=1057))
}

/// The kinds of payment a section code takes. None means it takes none.
pub(crate) fn natures(code: &str) -> &'static [i64] {
    const FUNDS: &[i64] = &[16, 27, 66, 67, 68, 69, 70, 73];
    match code.parse::<u16>() {
        Ok(1040..=1045) => &[27],
        Ok(1046) => &[16, 73],
        Ok(1048..=1050 | 1055 | 1056) => FUNDS,
        Ok(1051 | 1053) => &[16, 27, 73],
        Ok(1052) => &[71],
        Ok(1054) => &[72],
        Ok(1057) => &[16, 21, 27, 28, 49, 66, 67, 68, 69, 70, 73, 74, 75, 99],
        _ => &[],
    }
}

/// The kind of payment from its name or code.
pub fn nature(text: &str) -> Result<i64> {
    let text = text.trim().to_lowercase().replace(' ', "-");
    NATURES
        .iter()
        .find(|(name, _)| *name == text)
        .map(|(_, code)| *code)
        .or_else(|| text.parse().ok())
        .ok_or_else(|| {
            let names: Vec<_> = NATURES.iter().map(|(name, _)| *name).collect();
            Error::Validation(format!(
                "Choose the nature of the payment from {}, or give its code",
                names.join(", ")
            ))
        })
}

/// Check that a section takes this kind of payment.
pub(crate) fn check_nature(code: &str, nature: Option<i64>) -> Result<()> {
    let allowed = natures(code);
    let list = || {
        allowed
            .iter()
            .map(|code| {
                NATURES
                    .iter()
                    .find(|(_, known)| known == code)
                    .map_or_else(|| code.to_string(), |(name, _)| (*name).to_owned())
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    match nature {
        None if !allowed.is_empty() => Err(Error::Validation(format!(
            "Say what the payment is with --nature. Section code {code} takes {}",
            list()
        ))),
        Some(_) if allowed.is_empty() => Err(Error::Validation(format!(
            "Section code \"{code}\" takes no --nature"
        ))),
        Some(nature) if !allowed.contains(&nature) => Err(Error::Validation(format!(
            "Section code {code} takes a payment of {}",
            list()
        ))),
        _ => Ok(()),
    }
}

/// The code of a country from its name.
pub(crate) fn country(name: &str) -> Option<&'static str> {
    const ALIASES: &[(&str, &str)] = &[
        ("USA", "267"),
        ("US", "267"),
        ("UNITEDSTATES", "267"),
        ("UK", "265"),
        ("GREATBRITAIN", "265"),
        ("UAE", "264"),
        ("SOUTHKOREA", "133"),
        ("REPUBLICOFKOREA", "133"),
        ("RUSSIANFEDERATION", "204"),
        ("MEXICO", "160"),
        ("BAHAMAS", "251"),
        ("GAMBIA", "252"),
        ("MYANMAR", "170"),
        ("BURMA", "170"),
        ("MACAO", "146"),
        ("TURKIYE", "258"),
        ("CZECHIA", "66"),
        ("ESWATINI", "235"),
        ("NORTHMACEDONIA", "147"),
        ("TIMORLESTE", "73"),
        ("VATICANCITY", "271"),
    ];
    let plain = |text: &str| -> String {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_uppercase())
            .collect()
    };
    let name = plain(name);
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .or_else(|| COUNTRIES.iter().find(|(known, _)| plain(known) == name))
        .map(|(_, code)| *code)
}

impl Store {
    pub fn foreign_party(&self, company: i64, ledger: i64) -> Result<Option<ForeignParty>> {
        Ok(self
            .conn
            .read_row(
                "SELECT status, opted_out, tax_id FROM foreign_parties
                 WHERE company_id = ?1 AND ledger_id = ?2",
                [company, ledger],
                |r| {
                    Ok(ForeignParty {
                        status: r.get(0)?,
                        opted_out: r.get(1)?,
                        tax_id: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn save_foreign_party(
        &self,
        company: i64,
        ledger: i64,
        party: &ForeignParty,
    ) -> Result<()> {
        // Refuses a ledger of another company.
        self.ledger_profile(company, ledger)?;
        if !party.status.is_empty() && !STATUSES.iter().any(|(name, _)| *name == party.status) {
            return Err(Error::Validation(format!(
                "There is no status \"{}\"",
                party.status
            )));
        }
        let tax_id = party.tax_id.trim();
        if tax_id.len() > 25 || !tax_id.chars().all(|c| c.is_ascii_graphic() && c != '^') {
            return Err(Error::Validation(
                "A foreign tax number has up to 25 letters and digits".into(),
            ));
        }
        self.conn.change(
            "INSERT INTO foreign_parties(ledger_id, company_id, status, opted_out, tax_id)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(ledger_id) DO UPDATE SET status = excluded.status,
                opted_out = excluded.opted_out, tax_id = excluded.tax_id",
            params![ledger, company, party.status, party.opted_out, tax_id],
        )?;
        Ok(())
    }
}

const COUNTRIES: &[(&str, &str)] = &[
    ("AFGHANISTAN", "01"),
    ("AKROTIRI", "02"),
    ("ALBANIA", "03"),
    ("ALGERIA", "04"),
    ("AMERICAN SAMOA", "05"),
    ("ANDORRA", "06"),
    ("ANGOLA", "07"),
    ("ANGUILLA", "08"),
    ("ANTARCTICA", "09"),
    ("ANTIGUA AND BARBUDA", "10"),
    ("ARGENTINA", "11"),
    ("ARMENIA", "12"),
    ("ARUBA", "13"),
    ("ASHMORE AND CARTIER ISLANDS", "14"),
    ("AUSTRALIA", "15"),
    ("AUSTRIA", "16"),
    ("AZERBAIJAN", "17"),
    ("BAHRAIN", "18"),
    ("BAILIWICK OF GUERNSEY", "19"),
    ("BAILIWICK OF JERSEY", "20"),
    ("BAKER ISLAND", "21"),
    ("BANGLADESH", "22"),
    ("BARBADOS", "23"),
    ("BELARUS", "24"),
    ("BELGIUM", "25"),
    ("BELIZE", "26"),
    ("BENIN PORTO", "27"),
    ("BERMUDA", "28"),
    ("BHUTAN", "29"),
    ("BOLIVIA", "30"),
    ("BOSNIAAND HERZEGOVINA", "31"),
    ("BOTSWANA", "32"),
    ("BOUVET ISLAND", "33"),
    ("BRAZIL", "34"),
    ("BRITISH INDIAN OCEAN TERRITORY", "35"),
    ("BRUNEI", "36"),
    ("BULGARIA", "37"),
    ("BURKINA FASO", "38"),
    ("BURUNDI", "39"),
    ("CAMBODIA", "40"),
    ("CAMEROON", "41"),
    ("CANADA", "42"),
    ("CAPE VERDE", "43"),
    ("CAYMAN ISLANDS", "44"),
    ("CENTRAL AFRICAN REPUBLIC", "45"),
    ("CHAD", "46"),
    ("CHILE", "47"),
    ("CHINA", "48"),
    ("CHRISTMAS ISLAND", "49"),
    ("CLIPPERTON ISLAND", "50"),
    ("COCOS (KEELING) ISLANDS", "51"),
    ("COLOMBIA", "52"),
    ("COMMONWEALTH OF PUERTO RICO", "53"),
    ("COMMONWEALTH OF THE NORTHERN MARIANA ISLANDS", "54"),
    ("COMOROS", "55"),
    ("CONGO,DEMOCRATIC REPUBLIC OF THE", "56"),
    ("CONGO,REPUBLIC OF THE", "57"),
    ("COOK ISLANDS", "58"),
    ("CORAL SEA ISLANDS", "59"),
    ("CORAL SEA ISLANDS TERRITORY", "60"),
    ("COSTA RICA", "61"),
    ("COTE D'IVOIRE", "62"),
    ("CROATIA", "63"),
    ("CUBA", "64"),
    ("CYPRUS", "65"),
    ("CZECH REPUBLIC", "66"),
    ("DENMARK", "67"),
    ("DEPARTMENTAL COLLECTIVITY OF MAYOTTE", "68"),
    ("DHEKELIA", "69"),
    ("DJIBOUTI", "70"),
    ("DOMINICA", "71"),
    ("DOMINICAN REPUBLIC", "72"),
    ("EAST TIMOR (TIMORLASTE)", "73"),
    ("ECUADOR", "74"),
    ("EGYPT", "75"),
    ("ELSALVADOR", "76"),
    ("EQUATORIAL GUINEA", "77"),
    ("ERITREA", "78"),
    ("ESTONIA", "79"),
    ("ETHIOPIA", "80"),
    ("FALKLAND ISLANDS (ISLAS MALVINAS)", "81"),
    ("FAROE ISLANDS", "82"),
    ("FIJI", "83"),
    ("FINLAND", "84"),
    ("FRANCE", "85"),
    ("FRENCH GUIANA", "86"),
    ("FRENCH POLYNESIA", "87"),
    ("FRENCH SOUTHERN ISLANDS", "88"),
    ("GABON", "89"),
    ("GEORGIA", "90"),
    ("GERMANY", "91"),
    ("GEURNSEY", "92"),
    ("GHANA", "93"),
    ("GIBRALTAR", "94"),
    ("GREECE", "95"),
    ("GREENLAND", "96"),
    ("GRENADA", "97"),
    ("GUADELOUPE", "98"),
    ("GUAM", "100"),
    ("GUATEMALA", "101"),
    ("GUERNSEY", "102"),
    ("GUINEA", "103"),
    ("GUINEABISSAU", "104"),
    ("GUYANA", "105"),
    ("HAITI", "106"),
    ("HEARD ISLAND AND MCDONALD ISLANDS", "107"),
    ("HONDURAS", "108"),
    ("HONG KONG", "109"),
    ("HOWLAND ISLAND", "110"),
    ("HUNGARY", "111"),
    ("ICELAND", "112"),
    ("INDIA", "113"),
    ("INDONESIA", "114"),
    ("IRAN", "115"),
    ("IRAQ", "116"),
    ("IRELAND", "117"),
    ("ISLE OF MAN", "118"),
    ("ISRAEL", "119"),
    ("ITALY", "120"),
    ("JAMAICA", "121"),
    ("JAN MAYEN", "122"),
    ("JAPAN", "123"),
    ("JARVIS ISLAND", "124"),
    ("JERSEY", "125"),
    ("JOHNSTON ATOLL", "126"),
    ("JORDAN", "127"),
    ("KAZAKHSTAN", "128"),
    ("KENYA", "129"),
    ("KINGMAN REEF", "130"),
    ("KIRIBATI", "131"),
    ("KOREA, NORTH", "132"),
    ("KOREA, SOUTH", "133"),
    ("KOSOVO", "134"),
    ("KUWAIT", "135"),
    ("KYRGYZSTAN", "136"),
    ("LAOS", "137"),
    ("LATVIA", "138"),
    ("LEBANON", "139"),
    ("LESOTHO", "140"),
    ("LIBERIA", "141"),
    ("LIBYA", "142"),
    ("LIECHTENSTEIN", "143"),
    ("LITHUANIA", "144"),
    ("LUXEMBOURG", "145"),
    ("MACAU", "146"),
    ("MACEDONIA", "147"),
    ("MADAGASCAR", "148"),
    ("MALAWI", "149"),
    ("MALAYSIA", "150"),
    ("MALAYSIA (LABUAN)", "151"),
    ("MALDIVES", "152"),
    ("MALI", "153"),
    ("MALTA", "154"),
    ("MARSHALLISLANDS", "155"),
    ("MARTINIQUE", "156"),
    ("MAURITANIA", "157"),
    ("MAURITIUS", "158"),
    ("MAYOTTE", "159"),
    ("UNITED MEXICAN STATES", "160"),
    ("MICRONESIA, FEDERATED STATES OF", "161"),
    ("MIDWAY ISLANDS", "162"),
    ("MOLDOVA", "163"),
    ("MONACO", "164"),
    ("MONGOLIA", "165"),
    ("MONTENEGRO", "166"),
    ("MONTSERRAT", "167"),
    ("MOROCCO", "168"),
    ("MOZAMBIQUE", "169"),
    ("MYANMAR (BURMA)", "170"),
    ("NAMIBIA", "171"),
    ("NAURU", "172"),
    ("NAVASSA ISLAND", "173"),
    ("NEPAL", "174"),
    ("NETHERLANDS", "175"),
    ("NETHERLANDS ANTILLES", "176"),
    ("NEW CALEDONIA", "177"),
    ("NEWZEALAND", "178"),
    ("NICARAGUA", "179"),
    ("NIGER", "180"),
    ("NIGERIA", "181"),
    ("NIUE", "182"),
    ("NORFOLK ISLAND", "183"),
    ("NORTHERN MARIANA ISLANDS", "184"),
    ("NORWAY", "185"),
    ("OMAN", "186"),
    ("PAKISTAN", "187"),
    ("PALAU", "188"),
    ("PALMYRA ATOLL", "189"),
    ("PANAMA", "190"),
    ("PAPUA NEW GUINEA", "191"),
    ("PARACEL ISLANDS", "192"),
    ("PARAGUAY", "193"),
    ("PERU", "194"),
    ("PHILIPPINES", "195"),
    ("PITCAIRN ISLANDS", "196"),
    ("PITCAIRN, HENDERSON, DUCIE, AND OENO ISLANDS", "197"),
    ("POLAND", "198"),
    ("PORTUGAL", "199"),
    ("PUERTO RICO", "200"),
    ("QATAR", "201"),
    ("REUNION", "202"),
    ("ROMANIA", "203"),
    ("RUSSIA", "204"),
    ("RWANDA", "205"),
    ("SAINT BARTHELEMY", "206"),
    ("SAINT HELENA", "207"),
    ("SAINT KITTS AND NEVIS", "208"),
    ("SAINT LUCIA", "209"),
    ("SAINT MARTIN", "210"),
    ("SAINT PIERRE AND MIQUELON", "211"),
    ("SAINT VINCENT AND THE GRENADINES", "212"),
    ("SAMOA", "213"),
    ("SANMARINO", "214"),
    ("SAO TOME AND PRINCIPE", "215"),
    ("SAUDI ARABIA", "216"),
    ("SENEGAL", "217"),
    ("SERBIA", "218"),
    ("SEYCHELLES", "219"),
    ("SIERRA LEONE", "220"),
    ("SINGAPORE", "221"),
    ("SLOVAKIA", "222"),
    ("SLOVENIA", "223"),
    ("SOLOMON ISLANDS", "224"),
    ("SOMALIA", "225"),
    ("SOUTH AFRICA", "226"),
    ("SOUTH GEORGIA AND SOUTH SANDWICH ISLANDS", "227"),
    ("SPRATLY ISLANDS", "228"),
    ("SPAIN", "229"),
    ("SRI LANKA", "230"),
    ("ST. VINCENT & GRENADINES", "231"),
    ("SUDAN", "232"),
    ("SURINAME", "233"),
    ("SVALBARD", "234"),
    ("SWAZILAND", "235"),
    ("SWEDEN", "236"),
    ("SWITZERLAND", "237"),
    ("SYRIA", "238"),
    ("TAIWAN", "239"),
    ("TAJIKISTAN", "240"),
    ("TANZANIA", "241"),
    ("TERRITORIAL COLLECTIVITY OF ST. PIERRE & MIQUELON", "242"),
    ("TERRITORY OF AMERICAN SAMOA", "243"),
    ("TERRITORY OF ASHMORE AND CARTIER ISLANDS", "244"),
    ("TERRITORY OF CHRISTMAS ISLAND", "245"),
    ("TERRITORY OF COCOS (KEELING) ISLANDS", "246"),
    ("TERRITORY OF GUAM", "247"),
    ("TERRITORY OF HEARD ISLAND & MCDONALD ISLANDS", "248"),
    ("TERRITORY OF NORFOLK ISLAND", "249"),
    ("THAILAND", "250"),
    ("THE BAHAMAS", "251"),
    ("THE GAMBIA", "252"),
    ("TOGO", "253"),
    ("TOKELAU", "254"),
    ("TONGA", "255"),
    ("TRINIDAD AND TOBAGO", "256"),
    ("TUNISIA", "257"),
    ("TURKEY", "258"),
    ("TURKMENISTAN", "259"),
    ("TURKS AND CAICOS ISLANDS", "260"),
    ("TUVALU", "261"),
    ("UGANDA", "262"),
    ("UKRAINE", "263"),
    ("UNITED ARAB EMIRATES", "264"),
    ("UNITED KINGDOM", "265"),
    ("UNITED STATES VIRGIN ISLANDS", "266"),
    ("UNITED STATES OF AMERICA", "267"),
    ("URUGUAY", "268"),
    ("UZBEKISTAN", "269"),
    ("VANUATU", "270"),
    ("VATICAN CITY (HOLYSEE)", "271"),
    ("VENEZUELA", "272"),
    ("VIETNAM", "273"),
    ("VIRGIN ISLANDS, BRITISH", "274"),
    ("VIRGIN ISLANDS, U.S.", "275"),
    ("WAKE ISLAND", "276"),
    ("WALLIS AND FUTUNA", "277"),
    ("WESTERN SAHARA", "278"),
    ("YEMEN", "279"),
    ("ZAMBIA", "280"),
    ("ZIMBABWE", "281"),
    ("COMBODIA", "282"),
    ("CONGO", "283"),
    ("IVORY COAST", "284"),
    ("WEST INDIES", "285"),
    ("BRITISH VIRGIN ISLANDS", "286"),
];
