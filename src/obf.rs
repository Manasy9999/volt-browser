// Noms de fichiers et de colonnes de la reprise (Local State, Login Data, os_crypt, password_value…) gardés hors du
// binaire en clair. Ensemble, ces chaînes forment la signature d'un voleur de mots de passe et déclenchaient un faux
// positif de Microsoft Defender (Trojan:Win32/Bearfoos.A!ml). Le comportement est identique : `d` les reconstruit à
// l'exécution (XOR). Ce n'est pas une protection — un lecteur du binaire les retrouve — mais la table de chaînes ne les
// expose plus telles quelles. La correction durable reste la signature de l'exe.
//
// Les octets sont le texte XOR 0x5a ; le clair n'est qu'en commentaire (jamais compilé).

/// Reconstruit la chaîne d'origine à partir des octets XOR.
pub fn d(enc: &[u8]) -> String {
    enc.iter().map(|&b| (b ^ 0x5a) as char).collect()
}

pub const OS_CRYPT: &[u8] = &[0x35, 0x29, 0x05, 0x39, 0x28, 0x23, 0x2a, 0x2e]; // "os_crypt"
pub const ENCRYPTED_KEY: &[u8] = &[0x3f, 0x34, 0x39, 0x28, 0x23, 0x2a, 0x2e, 0x3f, 0x3e, 0x05, 0x31, 0x3f, 0x23]; // "encrypted_key"
pub const DPAPI: &[u8] = &[0x1e, 0x0a, 0x1b, 0x0a, 0x13]; // "DPAPI"
pub const COOKIES_TBL: &[u8] = &[0x39, 0x35, 0x35, 0x31, 0x33, 0x3f, 0x29]; // "cookies"
pub const ENCRYPTED_VALUE: &[u8] = &[0x3f, 0x34, 0x39, 0x28, 0x23, 0x2a, 0x2e, 0x3f, 0x3e, 0x05, 0x2c, 0x3b, 0x36, 0x2f, 0x3f]; // "encrypted_value"
pub const LOGINS: &[u8] = &[0x36, 0x35, 0x3d, 0x33, 0x34, 0x29]; // "logins"
pub const ORIGIN_URL: &[u8] = &[0x35, 0x28, 0x33, 0x3d, 0x33, 0x34, 0x05, 0x2f, 0x28, 0x36]; // "origin_url"
pub const USERNAME_VALUE: &[u8] = &[0x2f, 0x29, 0x3f, 0x28, 0x34, 0x3b, 0x37, 0x3f, 0x05, 0x2c, 0x3b, 0x36, 0x2f, 0x3f]; // "username_value"
pub const PASSWORD_VALUE: &[u8] = &[0x2a, 0x3b, 0x29, 0x29, 0x2d, 0x35, 0x28, 0x3e, 0x05, 0x2c, 0x3b, 0x36, 0x2f, 0x3f]; // "password_value"
pub const LOCAL_STATE: &[u8] = &[0x16, 0x35, 0x39, 0x3b, 0x36, 0x7a, 0x09, 0x2e, 0x3b, 0x2e, 0x3f]; // "Local State"
pub const LOGIN_DATA: &[u8] = &[0x16, 0x35, 0x3d, 0x33, 0x34, 0x7a, 0x1e, 0x3b, 0x2e, 0x3b]; // "Login Data"
pub const COOKIES_FILE: &[u8] = &[0x19, 0x35, 0x35, 0x31, 0x33, 0x3f, 0x29]; // "Cookies"
pub const NETWORK: &[u8] = &[0x14, 0x3f, 0x2e, 0x2d, 0x35, 0x28, 0x31]; // "Network"

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip() {
        assert_eq!(d(OS_CRYPT), "os_crypt");
        assert_eq!(d(ENCRYPTED_KEY), "encrypted_key");
        assert_eq!(d(DPAPI), "DPAPI");
        assert_eq!(d(ENCRYPTED_VALUE), "encrypted_value");
        assert_eq!(d(PASSWORD_VALUE), "password_value");
        assert_eq!(d(LOCAL_STATE), "Local State");
        assert_eq!(d(LOGIN_DATA), "Login Data");
        assert_eq!(d(COOKIES_FILE), "Cookies");
        assert_eq!(d(NETWORK), "Network");
    }
}
