//! Signs in, lists buckets, and opens a bucket in its own region.
use anyhow::{Context, Result, anyhow};
use aws_config::{BehaviorVersion, Region, SdkConfig, retry::RetryConfig};
use aws_sdk_s3::{
    Client,
    config::Credentials,
    error::{DisplayErrorContext, ProvideErrorMetadata, SdkError},
};

use crate::Target;

pub enum Access {
    /// Environment variables or ~/.aws, optionally a named profile.
    Aws(Option<String>),
    Keys { id: String, secret: String },
    Public,
}

#[derive(Clone)]
pub struct Account {
    shared: SdkConfig,
    endpoint: Option<String>,
}

impl Account {
    /// Sends nothing yet; wrong keys show up at the first request.
    pub async fn new(access: Access, region: Option<String>, endpoint: Option<String>) -> Self {
        let mut loader = aws_config::defaults(BehaviorVersion::latest())
            .retry_config(RetryConfig::standard().with_max_attempts(5));
        loader = match access {
            Access::Aws(None) => loader,
            Access::Aws(Some(profile)) => loader.profile_name(profile),
            Access::Keys { id, secret } => loader.credentials_provider(Credentials::new(id, secret, None, None, "typed")),
            Access::Public => loader.no_credentials(),
        };
        if let Some(r) = region {
            loader = loader.region(Region::new(r));
        }
        Account { shared: loader.load().await, endpoint }
    }

    fn region(&self) -> Region {
        self.shared.region().cloned().unwrap_or(Region::new("us-east-1"))
    }

    fn client(&self, region: &Region) -> Client {
        let mut c = aws_sdk_s3::config::Builder::from(&self.shared).region(region.clone());
        if let Some(e) = &self.endpoint {
            c = c.endpoint_url(e).force_path_style(true);
        }
        Client::from_conf(c.build())
    }

    /// Names of every bucket the account owns, sorted.
    pub async fn buckets(&self) -> Result<Vec<String>> {
        let out = self.client(&self.region()).list_buckets().send().await.map_err(|e| explain(&e))?;
        let mut names: Vec<String> = out.buckets.unwrap_or_default().into_iter().filter_map(|b| b.name).collect();
        names.sort();
        Ok(names)
    }

    /// Checks access with one small request. Returns the target and the region it was found in.
    pub async fn open(&self, bucket: &str, prefix: &str) -> Result<(Target, String)> {
        let mut region = self.region();
        let mut client = self.client(&region);
        for attempt in 0.. {
            let Err(e) = client.list_objects_v2().bucket(bucket).prefix(prefix).max_keys(1).send().await else { break };
            let actual = e.raw_response().and_then(|r| r.headers().get("x-amz-bucket-region")).map(str::to_owned);
            match actual {
                Some(r) if attempt == 0 && r != region.as_ref() => {
                    region = Region::new(r);
                    client = self.client(&region);
                }
                _ => return Err(explain(&e)),
            }
        }
        let target = Target {
            quick: self.client(&region),
            client,
            bucket: bucket.into(),
            prefix: prefix.into(),
            recursive: false,
            max_requests: 2000,
        };
        Ok((target, region.to_string()))
    }
}

/// Up to `len` bytes of a file from `offset`, and the file's full size. The range must not be empty.
pub async fn read(t: &Target, key: &str, offset: u64, len: u64) -> Result<(Vec<u8>, u64)> {
    let range = format!("bytes={offset}-{}", offset + len - 1);
    let out = t.quick.get_object().bucket(&t.bucket).key(key).range(range).send().await.map_err(|e| explain(&e))?;
    // "bytes 0-99/1234"
    let total = out.content_range().and_then(|r| r.rsplit('/').next()?.parse().ok());
    let total = total.context("the server didn't say how big the file is")?;
    let data = out.body.collect().await.context("the download was cut off")?;
    Ok((data.to_vec(), total))
}

/// S3's own words when it answered, otherwise everything known about the failure.
pub(crate) fn explain<E: ProvideErrorMetadata + std::error::Error + 'static>(
    e: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
) -> anyhow::Error {
    match e.as_service_error().map(|s| (s.code(), s.message())) {
        Some((Some(code), Some(message))) => anyhow!("{message} ({code})"),
        _ => anyhow!("{}", DisplayErrorContext(e)),
    }
}
