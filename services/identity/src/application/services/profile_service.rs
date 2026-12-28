//! A signed-in user's own profile. Names are free to change; a new phone number
//! is saved only with the code sent to it, because sign-in, push and the inbox
//! take the number as the person.

use std::sync::Arc;

use logisticos_errors::{AppError, AppResult};
use logisticos_events::{envelope::Event, payloads::OtpRequested, producer::KafkaProducer, topics};
use logisticos_types::UserId;
use rand::Rng;

use super::tenant_service::normalise_phone;
use crate::{
    application::commands::UpdateUserSelfCommand,
    domain::{entities::User, repositories::UserRepository},
    infrastructure::cache::RedisCache,
};

pub const CODE_NEEDED: &str = "A new phone number needs the code we send to it.";
pub const WRONG_CODE: &str = "That code is wrong or has expired. Your number has not changed.";
pub const PHONE_TAKEN: &str = "This phone number is already used by another account.";
pub const NOT_A_NUMBER: &str = "Enter the number with its country code, for example +63 917 555 0123.";
pub const ALREADY_YOURS: &str = "This is already your confirmed number.";
pub const TOO_MANY_CODES: &str = "Too many codes requested. Please try again in a few minutes.";
pub const NOT_SENT: &str = "We could not send a code right now. Your number has not changed.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneEdit {
    Changed,
    Removed,
}

pub struct ProfileService {
    users: Arc<dyn UserRepository>,
    cache: Arc<RedisCache>,
    kafka: Arc<KafkaProducer>,
}

impl ProfileService {
    pub fn new(users: Arc<dyn UserRepository>, cache: Arc<RedisCache>, kafka: Arc<KafkaProducer>) -> Self {
        Self { users, cache, kafka }
    }

    async fn user(&self, id: &UserId) -> AppResult<User> {
        self.users.find_by_id(id).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "User", id: id.inner().to_string() })
    }

    /// Text a code to a number the user wants on their profile. Returns the
    /// number as it will be stored. Says nothing about who else has it.
    pub async fn send_phone_code(&self, id: &UserId, raw: &str) -> AppResult<String> {
        let phone = callable(raw).ok_or_else(|| AppError::Validation(NOT_A_NUMBER.into()))?;
        if self.user(id).await?.confirmed_phone() == Some(phone.as_str()) {
            return Err(AppError::Validation(ALREADY_YOURS.into()));
        }

        let code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32));
        let stored = self.cache.store_phone_code(id.inner(), &phone, &code).await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis: {e}")))?;
        if !stored {
            return Err(AppError::BusinessRule(TOO_MANY_CODES.into()));
        }

        let event = Event::new(
            "identity",
            topics::OTP_REQUESTED,
            uuid::Uuid::nil(), // as for sign-in codes: engagement ignores it
            OtpRequested { email: String::new(), otp_code: code, phone_number: phone.clone() },
        );
        if let Err(e) = self.kafka.publish_event(topics::OTP_REQUESTED, &event).await {
            tracing::error!(user_id = %id, error = %e, "phone change code not published");
            return Err(AppError::ServiceUnavailable(NOT_SENT.into()));
        }
        Ok(phone)
    }

    /// Change the caller's own names or number. All or nothing: a refused number
    /// leaves the names as they were too.
    pub async fn update(&self, id: &UserId, cmd: UpdateUserSelfCommand) -> AppResult<(User, Option<PhoneEdit>)> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let mut user = self.user(id).await?;
        let edit = match cmd.phone_number.as_deref().map(str::trim) {
            None => None,
            Some("") if user.phone_number.is_none() => None,
            Some("") => {
                self.users.set_phone(id, None).await.map_err(AppError::Internal)?;
                user.phone_number = None;
                user.phone_confirmed = false;
                Some(PhoneEdit::Removed)
            }
            Some(raw) => {
                let phone = normalise_phone(raw);
                let same = user.phone_number.as_deref().map(normalise_phone).as_ref() == Some(&phone);
                let code = cmd.phone_code.as_deref().map(str::trim).filter(|c| !c.is_empty());
                match code {
                    _ if same && user.phone_confirmed => None,
                    None if same => None,
                    None => return Err(AppError::Validation(CODE_NEEDED.into())),
                    Some(code) => {
                        self.confirm(id, &phone, code).await?;
                        user.phone_number = Some(phone);
                        user.phone_confirmed = true;
                        Some(PhoneEdit::Changed)
                    }
                }
            }
        };

        if let Some(first_name) = cmd.first_name {
            user.first_name = first_name;
        }
        if let Some(last_name) = cmd.last_name {
            user.last_name = last_name;
        }
        user.updated_at = chrono::Utc::now();
        self.users.save(&user).await.map_err(AppError::Internal)?;
        tracing::info!(user_id = %user.id, phone = ?edit, "User self-updated profile");
        Ok((user, edit))
    }

    /// Only a code that was really sent counts: the fixed development code is
    /// for sign-in and proves nothing about a number.
    async fn confirm(&self, id: &UserId, phone: &str, code: &str) -> AppResult<()> {
        let right = self.cache.verify_phone_code(id.inner(), phone, code).await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis: {e}")))?;
        if !right {
            return Err(AppError::Validation(WRONG_CODE.into()));
        }
        if !self.users.set_phone(id, Some(phone)).await.map_err(AppError::Internal)? {
            return Err(AppError::Conflict(PHONE_TAKEN.into()));
        }
        Ok(())
    }
}

/// The stored form of a number a text can reach: a country code, which never
/// starts with 0, and 7 to 15 digits in all.
fn callable(raw: &str) -> Option<String> {
    let phone = normalise_phone(raw);
    let digits = phone.strip_prefix('+')?;
    let ok = (7..=15).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.chars().all(|c| c.is_ascii_digit());
    ok.then_some(phone)
}

#[cfg(test)]
mod tests {
    use super::callable;

    #[test]
    fn only_a_full_international_number_gets_a_code() {
        assert_eq!(callable(" +63 917 555-0123 ").as_deref(), Some("+639175550123"));
        assert_eq!(callable("971501234567").as_deref(), Some("+971501234567"));
        for bad in ["", "abc", "+63", "0917 555 0123", "+63+9175550123", "+1234567890123456"] {
            assert_eq!(callable(bad), None, "{bad}");
        }
    }
}
