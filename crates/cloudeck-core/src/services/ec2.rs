//! EC2: instances, volumes, Elastic IPs, security groups and their rules, and what instances are made from:
//! snapshots, AMIs, key pairs and launch templates.

use aws_sdk_ec2::{
    Client,
    types::{
        Filter, Image, Instance, IpPermission, IpRange, Ipv6Range, KeyPairInfo, LaunchTemplate,
        ResponseLaunchTemplateData, Snapshot, Tag, UserIdGroupPair,
    },
};
use jiff::Timestamp;

use super::{input, tags_section, timestamp, vpc::in_vpc, when};
use crate::{
    backend::BackendError,
    errors::Errors,
    resource::{Action, Cell, Details, Item, Kind, Page, Scope, Section, Tone},
};

type Result<T> = std::result::Result<T, BackendError>;

pub(super) fn name_tag(tags: &[Tag]) -> Option<&str> {
    tags.iter()
        .find(|tag| tag.key() == Some("Name"))
        .and_then(|tag| tag.value())
}

pub(super) fn tags(tags: &[Tag]) -> Section {
    tags_section(tags.iter().map(|tag| (tag.key(), tag.value())))
}

pub(super) fn state_tone(state: &str) -> Tone {
    match state {
        "running" | "in-use" | "available" | "attached" | "active" | "completed" => Tone::Good,
        "pending" | "stopping" | "shutting-down" | "creating" | "deleting" | "attaching"
        | "detaching" | "pending-acceptance" | "pendingacceptance" | "provisioning"
        | "initiating-request" | "recovering" | "transient" => Tone::Warn,
        "error" | "failed" | "rejected" | "invalid" => Tone::Bad,
        _ => Tone::Muted,
    }
}

fn instance_state(instance: &Instance) -> String {
    instance
        .state()
        .and_then(|state| state.name())
        .map(|name| name.as_str().to_owned())
        .unwrap_or_default()
}

pub async fn list(
    client: &Client,
    kind: Kind,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    match kind {
        Kind::Ec2Instances => instances(client, scope, token, errors).await,
        Kind::Ec2Volumes => volumes(client, token, errors).await,
        Kind::Ec2Addresses => addresses(client, errors).await,
        Kind::Ec2SecurityGroups => security_groups(client, scope, token, errors).await,
        Kind::Ec2SecurityGroupRules => rules(client, scope, token, errors).await,
        Kind::Ec2Snapshots => snapshots(client, token, errors).await,
        Kind::Ec2Images => images(client, token, errors).await,
        Kind::Ec2KeyPairs => key_pairs(client, errors).await,
        Kind::Ec2LaunchTemplates => launch_templates(client, token, errors).await,
        _ => Err(BackendError::Other(format!("{kind:?} is no EC2 list"))),
    }
}

async fn instances(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let output = client
        .describe_instances()
        .set_filters(in_vpc(scope, "vpc-id"))
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    let items = output
        .reservations()
        .iter()
        .flat_map(|reservation| reservation.instances())
        .map(|instance| {
            let id = instance.instance_id().unwrap_or_default();
            let name = name_tag(instance.tags()).unwrap_or_default();
            let state = instance_state(instance);
            let groups: Vec<String> = instance
                .security_groups()
                .iter()
                .filter_map(|group| group.group_id().map(ToOwned::to_owned))
                .collect();
            Item::new(
                id,
                if name.is_empty() { id } else { name },
                vec![
                    Cell::text(name),
                    Cell::muted(id),
                    Cell::text(&state).tone(state_tone(&state)),
                    Cell::text(
                        instance
                            .instance_type()
                            .map(|t| t.as_str())
                            .unwrap_or_default(),
                    ),
                    Cell::muted(
                        instance
                            .placement()
                            .and_then(|placement| placement.availability_zone())
                            .unwrap_or_default(),
                    ),
                    Cell::text(instance.public_ip_address().unwrap_or_default()),
                    Cell::muted(instance.private_ip_address().unwrap_or_default()),
                    Cell::time(instance.launch_time().map(timestamp)),
                ],
            )
            .state(state)
            .opens(Kind::Ec2SecurityGroups, Scope::SecurityGroups(groups))
        })
        .collect();
    Ok(Page {
        items,
        next: output.next_token().map(ToOwned::to_owned),
    })
}

async fn volumes(client: &Client, token: Option<String>, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_volumes()
        .max_results(500)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    let items = output
        .volumes()
        .iter()
        .map(|volume| {
            let id = volume.volume_id().unwrap_or_default();
            let name = name_tag(volume.tags()).unwrap_or_default();
            let state = volume
                .state()
                .map(|s| s.as_str().to_owned())
                .unwrap_or_default();
            let size = i64::from(volume.size().unwrap_or_default());
            Item::new(
                id,
                if name.is_empty() { id } else { name },
                vec![
                    Cell::text(name),
                    Cell::muted(id),
                    Cell::number(format!("{size} GiB"), size),
                    Cell::text(volume.volume_type().map(|t| t.as_str()).unwrap_or_default()),
                    Cell::text(&state).tone(state_tone(&state)),
                    Cell::text(
                        volume
                            .attachments()
                            .first()
                            .and_then(|attachment| attachment.instance_id())
                            .unwrap_or_default(),
                    ),
                    Cell::muted(volume.availability_zone().unwrap_or_default()),
                    Cell::time(volume.create_time().map(timestamp)),
                ],
            )
            .state(state)
        })
        .collect();
    Ok(Page {
        items,
        next: output.next_token().map(ToOwned::to_owned),
    })
}

async fn addresses(client: &Client, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_addresses()
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    let items = output
        .addresses()
        .iter()
        .map(|address| {
            let ip = address.public_ip().unwrap_or_default();
            let name = name_tag(address.tags()).unwrap_or_default();
            let associated = address.association_id().is_some();
            Item::new(
                address.allocation_id().unwrap_or(ip),
                if name.is_empty() { ip } else { name },
                vec![
                    Cell::text(name),
                    Cell::text(ip),
                    Cell::muted(address.allocation_id().unwrap_or_default()),
                    Cell::text(address.instance_id().unwrap_or_default()),
                    Cell::muted(address.private_ip_address().unwrap_or_default()),
                ],
            )
            .state(if associated { "associated" } else { "free" })
        })
        .collect();
    Ok(Page { items, next: None })
}

async fn security_groups(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let request = match scope {
        Scope::SecurityGroups(ids) if ids.is_empty() => return Ok(Page::default()),
        Scope::SecurityGroups(ids) => client
            .describe_security_groups()
            .set_group_ids(Some(ids.clone())),
        _ => client
            .describe_security_groups()
            .set_filters(in_vpc(scope, "vpc-id"))
            .max_results(1000)
            .set_next_token(token),
    };
    let output = request.send().await.map_err(|error| errors.sdk(error))?;
    let items = output
        .security_groups()
        .iter()
        .map(|group| {
            let id = group.group_id().unwrap_or_default();
            let name = group.group_name().unwrap_or_default();
            let inbound = group.ip_permissions().len() as i64;
            let outbound = group.ip_permissions_egress().len() as i64;
            Item::new(
                id,
                name,
                vec![
                    Cell::text(name),
                    Cell::muted(id),
                    Cell::muted(group.vpc_id().unwrap_or_default()),
                    Cell::number(inbound.to_string(), inbound),
                    Cell::number(outbound.to_string(), outbound),
                    Cell::muted(group.description().unwrap_or_default()),
                ],
            )
            .opens(
                Kind::Ec2SecurityGroupRules,
                Scope::SecurityGroup(id.to_owned()),
            )
        })
        .collect();
    Ok(Page {
        items,
        next: output.next_token().map(ToOwned::to_owned),
    })
}

async fn rules(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let Scope::SecurityGroup(group) = scope else {
        return Err(BackendError::Other(
            "rules belong to a security group".into(),
        ));
    };
    let output = client
        .describe_security_group_rules()
        .filters(Filter::builder().name("group-id").values(group).build())
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    let items = output
        .security_group_rules()
        .iter()
        .map(|rule| {
            let id = rule.security_group_rule_id().unwrap_or_default();
            let egress = rule.is_egress().unwrap_or_default();
            let protocol = match rule.ip_protocol().unwrap_or_default() {
                "-1" => "all".to_owned(),
                other => other.to_owned(),
            };
            let ports = match (rule.from_port(), rule.to_port()) {
                (Some(-1), _) | (None, _) => "all".to_owned(),
                (Some(from), Some(to)) if from == to => from.to_string(),
                (Some(0), Some(65535)) => "all".to_owned(),
                (Some(from), Some(to)) => format!("{from}-{to}"),
                (Some(from), None) => from.to_string(),
            };
            let peer = rule
                .cidr_ipv4()
                .or(rule.cidr_ipv6())
                .or(rule.prefix_list_id())
                .or(rule
                    .referenced_group_info()
                    .and_then(|group| group.group_id()))
                .unwrap_or_default();
            let open_to_world = matches!(peer, "0.0.0.0/0" | "::/0") && !egress;
            Item::new(
                id,
                format!(
                    "{} {protocol} {ports} {peer}",
                    if egress { "out" } else { "in" }
                ),
                vec![
                    Cell::text(if egress { "outbound" } else { "inbound" }),
                    Cell::text(&protocol),
                    Cell::text(&ports),
                    Cell::text(peer).tone(if open_to_world {
                        Tone::Warn
                    } else {
                        Tone::Normal
                    }),
                    Cell::muted(rule.description().unwrap_or_default()),
                    Cell::muted(id),
                ],
            )
            .state(if egress { "egress" } else { "ingress" })
        })
        .collect();
    Ok(Page {
        items,
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// The snapshots of this account: without the owner AWS lists every public one there is.
async fn snapshots(client: &Client, token: Option<String>, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_snapshots()
        .owner_ids("self")
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: snapshot_items(output.snapshots()),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// The newest first, like the other lists with a time; AWS gives them in no order.
pub(crate) fn snapshot_items(snapshots: &[Snapshot]) -> Vec<Item> {
    let mut snapshots: Vec<&Snapshot> = snapshots.iter().collect();
    snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.start_time().map(timestamp)));
    snapshots.into_iter().map(snapshot_item).collect()
}

fn snapshot_item(snapshot: &Snapshot) -> Item {
    let id = snapshot.snapshot_id().unwrap_or_default();
    let name = name_tag(snapshot.tags()).unwrap_or_default();
    let state = snapshot
        .state()
        .map(|state| state.as_str())
        .unwrap_or_default();
    let size = i64::from(snapshot.volume_size().unwrap_or_default());
    // while it is being made, how far it is
    let shown = match (state, snapshot.progress()) {
        ("pending", Some(progress)) if !progress.is_empty() => format!("{state} {progress}"),
        _ => state.to_owned(),
    };
    Item::new(
        id,
        if name.is_empty() { id } else { name },
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::number(format!("{size} GiB"), size),
            Cell::text(shown).tone(state_tone(state)),
            Cell::time(snapshot.start_time().map(timestamp)),
            Cell::text(volume_of(snapshot)),
            Cell::muted(snapshot.description().unwrap_or_default()),
        ],
    )
    .state(state)
}

/// The volume a snapshot was taken of; a copied snapshot has none, which AWS writes as `vol-ffffffff`.
fn volume_of(snapshot: &Snapshot) -> &str {
    match snapshot.volume_id() {
        Some("vol-ffffffff") | None => "",
        Some(volume) => volume,
    }
}

/// The AMIs of this account: without the owner AWS lists every public one there is.
async fn images(client: &Client, token: Option<String>, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_images()
        .owners("self")
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: image_items(output.images()),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// The newest first, like the snapshots.
pub(crate) fn image_items(images: &[Image]) -> Vec<Item> {
    let mut images: Vec<&Image> = images.iter().collect();
    images.sort_by_key(|image| std::cmp::Reverse(date(image.creation_date())));
    images.into_iter().map(image_item).collect()
}

/// AWS gives the dates of an AMI as text: `2026-05-01T10:00:00.000Z`.
fn date(text: Option<&str>) -> Option<Timestamp> {
    text?.parse().ok()
}

fn image_item(image: &Image) -> Item {
    let id = image.image_id().unwrap_or_default();
    let name = image.name().or(name_tag(image.tags())).unwrap_or_default();
    let state = image
        .state()
        .map(|state| state.as_str())
        .unwrap_or_default();
    Item::new(
        id,
        if name.is_empty() { id } else { name },
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(state).tone(state_tone(state)),
            Cell::time(date(image.creation_date())),
            Cell::text(
                image
                    .architecture()
                    .map(|architecture| architecture.as_str())
                    .unwrap_or_default(),
            ),
            Cell::text(image.platform_details().unwrap_or_default()),
        ],
    )
    .state(state)
}

async fn key_pairs(client: &Client, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_key_pairs()
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output.key_pairs().iter().map(key_pair_item).collect(),
        next: None,
    })
}

pub(crate) fn key_pair_item(key: &KeyPairInfo) -> Item {
    let name = key.key_name().unwrap_or_default();
    let id = key.key_pair_id().unwrap_or(name);
    Item::new(
        id,
        name,
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(key.key_type().map(|kind| kind.as_str()).unwrap_or_default()),
            Cell::time(key.create_time().map(timestamp)),
            Cell::muted(key.key_fingerprint().unwrap_or_default()),
        ],
    )
}

async fn launch_templates(client: &Client, token: Option<String>, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_launch_templates()
        .max_results(200)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output
            .launch_templates()
            .iter()
            .map(launch_template_item)
            .collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// Who made something, without the account in front: `user/alice` of `arn:aws:iam::111122223333:user/alice`.
fn creator(arn: &str) -> &str {
    arn.rsplit_once(':').map_or(arn, |(_, name)| name)
}

pub(crate) fn launch_template_item(template: &LaunchTemplate) -> Item {
    let id = template.launch_template_id().unwrap_or_default();
    let name = template.launch_template_name().unwrap_or_default();
    let version = |number: Option<i64>| match number {
        Some(number) => Cell::number(number.to_string(), number),
        None => Cell::empty(),
    };
    Item::new(
        id,
        if name.is_empty() { id } else { name },
        vec![
            Cell::text(name),
            Cell::muted(id),
            version(template.default_version_number()),
            version(template.latest_version_number()),
            Cell::time(template.create_time().map(timestamp)),
            Cell::muted(creator(template.created_by().unwrap_or_default())),
        ],
    )
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "",
    }
}

pub(crate) fn snapshot_details(snapshot: &Snapshot) -> Vec<Section> {
    vec![
        Section::new("Snapshot")
            .field_opt("ID", snapshot.snapshot_id())
            .field_opt("Name", name_tag(snapshot.tags()))
            .field(
                "State",
                snapshot
                    .state()
                    .map(|state| state.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("Progress", snapshot.progress())
            .field_opt("Message", snapshot.state_message())
            .field_opt(
                "Size",
                snapshot.volume_size().map(|size| format!("{size} GiB")),
            )
            .field("Volume", volume_of(snapshot))
            .field("Started", when(snapshot.start_time()))
            .field("Completed", when(snapshot.completion_time()))
            .field_opt("Description", snapshot.description())
            .field("Encrypted", yes_no(snapshot.encrypted()))
            .field_opt("KMS key", snapshot.kms_key_id())
            .field(
                "Storage tier",
                snapshot
                    .storage_tier()
                    .map(|tier| tier.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("Owner", snapshot.owner_id()),
        tags(snapshot.tags()),
    ]
}

pub(crate) fn image_details(image: &Image) -> Vec<Section> {
    let at = |text: Option<&str>| match date(text) {
        Some(at) => at.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        None => text.unwrap_or_default().to_owned(),
    };
    // per device, the snapshot it is made from and the volume it becomes
    let mut volumes = Section::new("Volumes");
    volumes.fields = image
        .block_device_mappings()
        .iter()
        .map(|mapping| {
            let ebs = mapping.ebs();
            let value = [
                ebs.and_then(|ebs| ebs.snapshot_id()).map(ToOwned::to_owned),
                ebs.and_then(|ebs| ebs.volume_size())
                    .map(|size| format!("{size} GiB")),
                ebs.and_then(|ebs| ebs.volume_type())
                    .map(|kind| kind.as_str().to_owned()),
                ebs.and_then(|ebs| ebs.encrypted())
                    .filter(|encrypted| *encrypted)
                    .map(|_| "encrypted".to_owned()),
                mapping.virtual_name().map(ToOwned::to_owned),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
            (mapping.device_name().unwrap_or_default().to_owned(), value)
        })
        .collect();
    vec![
        Section::new("AMI")
            .field_opt("ID", image.image_id())
            .field_opt("Name", image.name())
            .field_opt("Description", image.description())
            .field(
                "State",
                image
                    .state()
                    .map(|state| state.as_str())
                    .unwrap_or_default(),
            )
            .field_opt(
                "Reason",
                image.state_reason().and_then(|reason| reason.message()),
            )
            .field(
                "Architecture",
                image
                    .architecture()
                    .map(|architecture| architecture.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("Platform", image.platform_details())
            .field(
                "Virtualization",
                image
                    .virtualization_type()
                    .map(|kind| kind.as_str())
                    .unwrap_or_default(),
            )
            .field(
                "Root device",
                match (image.root_device_name(), image.root_device_type()) {
                    (Some(name), Some(kind)) => format!("{name} ({})", kind.as_str()),
                    (name, _) => name.unwrap_or_default().to_owned(),
                },
            )
            .field(
                "Boot mode",
                image
                    .boot_mode()
                    .map(|mode| mode.as_str())
                    .unwrap_or_default(),
            )
            .field("Public", yes_no(image.public()))
            .field("Created", at(image.creation_date()))
            .field("Deprecated", at(image.deprecation_time()))
            .field("Last launched", at(image.last_launched_time()))
            .field_opt("From instance", image.source_instance_id())
            .field_opt("Owner", image.owner_id()),
        volumes,
        tags(image.tags()),
    ]
}

pub(crate) fn key_pair_details(key: &KeyPairInfo) -> Vec<Section> {
    vec![
        Section::new("Key pair")
            .field_opt("ID", key.key_pair_id())
            .field_opt("Name", key.key_name())
            .field(
                "Type",
                key.key_type().map(|kind| kind.as_str()).unwrap_or_default(),
            )
            .field_opt("Fingerprint", key.key_fingerprint())
            .field("Created", when(key.create_time()))
            .field_opt("Public key", key.public_key().map(str::trim)),
        tags(key.tags()),
    ]
}

/// The details of a launch template, with the `settings` of its default version if they could be read.
pub(crate) fn launch_template_details(
    template: &LaunchTemplate,
    settings: Option<&ResponseLaunchTemplateData>,
) -> Vec<Section> {
    let version = |number: Option<i64>| number.map(|number| number.to_string());
    let mut sections = vec![
        Section::new("Launch template")
            .field_opt("ID", template.launch_template_id())
            .field_opt("Name", template.launch_template_name())
            .field_opt(
                "Default version",
                version(template.default_version_number()),
            )
            .field_opt("Latest version", version(template.latest_version_number()))
            .field("Created", when(template.create_time()))
            .field_opt("Created by", template.created_by()),
    ];
    sections.extend(settings.map(launch_settings));
    sections.push(tags(template.tags()));
    sections
}

/// The version of a launch template that starts instances unless another is asked for.
pub const DEFAULT_VERSION: &str = "$Default";

/// What a version of a launch template starts instances with. The user data stays out: it often holds passwords.
fn launch_settings(data: &ResponseLaunchTemplateData) -> Section {
    let interface = data.network_interfaces().first();
    let groups = data
        .security_group_ids()
        .iter()
        .chain(data.security_groups())
        .chain(
            interface
                .map(|interface| interface.groups())
                .unwrap_or_default(),
        )
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let volumes = data
        .block_device_mappings()
        .iter()
        .map(|mapping| {
            let ebs = mapping.ebs();
            [
                mapping.device_name().map(ToOwned::to_owned),
                ebs.and_then(|ebs| ebs.volume_size())
                    .map(|size| format!("{size} GiB")),
                ebs.and_then(|ebs| ebs.volume_type())
                    .map(|kind| kind.as_str().to_owned()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ");
    Section::new("Default version")
        .field_opt("AMI", data.image_id())
        .field(
            "Instance type",
            data.instance_type()
                .map(|kind| kind.as_str())
                .unwrap_or_default(),
        )
        .field_opt("Key pair", data.key_name())
        .field("Security groups", groups)
        .field_opt(
            "Subnet",
            interface.and_then(|interface| interface.subnet_id()),
        )
        .field(
            "Public IP",
            yes_no(interface.and_then(|interface| interface.associate_public_ip_address())),
        )
        .field_opt(
            "IAM profile",
            data.iam_instance_profile()
                .and_then(|profile| profile.arn().or(profile.name())),
        )
        .field("Volumes", volumes)
        .field(
            "Metadata (IMDS)",
            data.metadata_options()
                .and_then(|options| options.http_tokens())
                .map(|tokens| match tokens.as_str() {
                    "required" => "IMDSv2 only".to_owned(),
                    other => format!("tokens {other}"),
                })
                .unwrap_or_default(),
        )
        .field(
            "User data",
            match data.user_data() {
                Some(data) if !data.is_empty() => "set",
                _ => "",
            },
        )
}

pub async fn describe(
    client: &Client,
    kind: Kind,
    item: &Item,
    errors: &Errors,
) -> Result<Details> {
    match kind {
        Kind::Ec2Snapshots => {
            let output = client
                .describe_snapshots()
                .snapshot_ids(&item.id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let snapshot = output
                .snapshots()
                .first()
                .ok_or_else(|| BackendError::Other(format!("snapshot {} not found", item.id)))?;
            Ok(Details {
                sections: snapshot_details(snapshot),
            })
        }
        Kind::Ec2Images => {
            let output = client
                .describe_images()
                .image_ids(&item.id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let image = output
                .images()
                .first()
                .ok_or_else(|| BackendError::Other(format!("AMI {} not found", item.id)))?;
            Ok(Details {
                sections: image_details(image),
            })
        }
        Kind::Ec2KeyPairs => {
            let output = client
                .describe_key_pairs()
                .key_pair_ids(&item.id)
                .include_public_key(true)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let key = output
                .key_pairs()
                .first()
                .ok_or_else(|| BackendError::Other(format!("key pair {} not found", item.id)))?;
            Ok(Details {
                sections: key_pair_details(key),
            })
        }
        Kind::Ec2LaunchTemplates => {
            let (output, versions) = tokio::join!(
                client
                    .describe_launch_templates()
                    .launch_template_ids(&item.id)
                    .send(),
                client
                    .describe_launch_template_versions()
                    .launch_template_id(&item.id)
                    .versions(DEFAULT_VERSION)
                    .send(),
            );
            let output = output.map_err(|error| errors.sdk(error))?;
            let template = output.launch_templates().first().ok_or_else(|| {
                BackendError::Other(format!("launch template {} not found", item.id))
            })?;
            // the template shows without its settings too, for who may not read the versions
            let versions = versions.ok();
            let settings = versions
                .as_ref()
                .and_then(|versions| versions.launch_template_versions().first())
                .and_then(|version| version.launch_template_data());
            Ok(Details {
                sections: launch_template_details(template, settings),
            })
        }
        Kind::Ec2Instances => {
            let output = client
                .describe_instances()
                .instance_ids(&item.id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let instance = output
                .reservations()
                .iter()
                .flat_map(|reservation| reservation.instances())
                .next()
                .ok_or_else(|| BackendError::Other(format!("instance {} not found", item.id)))?;
            let groups = instance
                .security_groups()
                .iter()
                .map(|group| {
                    format!(
                        "{} ({})",
                        group.group_name().unwrap_or_default(),
                        group.group_id().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let volumes = instance
                .block_device_mappings()
                .iter()
                .map(|mapping| {
                    format!(
                        "{} {}",
                        mapping.device_name().unwrap_or_default(),
                        mapping
                            .ebs()
                            .and_then(|ebs| ebs.volume_id())
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            Ok(Details {
                sections: vec![
                    Section::new("Instance")
                        .field("ID", instance.instance_id().unwrap_or_default())
                        .field_opt("Name", name_tag(instance.tags()))
                        .field("State", instance_state(instance))
                        .field(
                            "Type",
                            instance
                                .instance_type()
                                .map(|t| t.as_str())
                                .unwrap_or_default(),
                        )
                        .field("Launched", when(instance.launch_time()))
                        .field_opt("Image", instance.image_id())
                        .field_opt("Platform", instance.platform_details())
                        .field(
                            "Architecture",
                            instance
                                .architecture()
                                .map(|a| a.as_str())
                                .unwrap_or_default(),
                        )
                        .field_opt("Key pair", instance.key_name()),
                    Section::new("Network")
                        .field_opt("VPC", instance.vpc_id())
                        .field_opt("Subnet", instance.subnet_id())
                        .field_opt(
                            "Zone",
                            instance
                                .placement()
                                .and_then(|placement| placement.availability_zone()),
                        )
                        .field_opt("Public IP", instance.public_ip_address())
                        .field_opt("Public DNS", instance.public_dns_name())
                        .field_opt("Private IP", instance.private_ip_address())
                        .field_opt("Private DNS", instance.private_dns_name())
                        .field("Security groups", groups),
                    Section::new("Storage and access")
                        .field("Volumes", volumes)
                        .field_opt(
                            "IAM profile",
                            instance.iam_instance_profile().and_then(|p| p.arn()),
                        )
                        .field(
                            "Metadata (IMDS)",
                            instance
                                .metadata_options()
                                .and_then(|options| options.http_tokens())
                                .map(|tokens| match tokens.as_str() {
                                    "required" => "IMDSv2 only".to_owned(),
                                    other => format!("tokens {other}"),
                                })
                                .unwrap_or_default(),
                        ),
                    tags(instance.tags()),
                ],
            })
        }
        Kind::Ec2Volumes => {
            let output = client
                .describe_volumes()
                .volume_ids(&item.id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let volume = output
                .volumes()
                .first()
                .ok_or_else(|| BackendError::Other(format!("volume {} not found", item.id)))?;
            let attachments = volume
                .attachments()
                .iter()
                .map(|a| {
                    format!(
                        "{} as {}",
                        a.instance_id().unwrap_or_default(),
                        a.device().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            Ok(Details {
                sections: vec![
                    Section::new("Volume")
                        .field("ID", volume.volume_id().unwrap_or_default())
                        .field_opt("Name", name_tag(volume.tags()))
                        .field(
                            "State",
                            volume.state().map(|s| s.as_str()).unwrap_or_default(),
                        )
                        .field("Size", format!("{} GiB", volume.size().unwrap_or_default()))
                        .field(
                            "Type",
                            volume.volume_type().map(|t| t.as_str()).unwrap_or_default(),
                        )
                        .field_opt("IOPS", volume.iops().map(|iops| iops.to_string()))
                        .field_opt(
                            "Throughput",
                            volume.throughput().map(|t| format!("{t} MiB/s")),
                        )
                        .field(
                            "Encrypted",
                            if volume.encrypted().unwrap_or_default() {
                                "yes"
                            } else {
                                "no"
                            },
                        )
                        .field_opt("Zone", volume.availability_zone())
                        .field_opt("From snapshot", volume.snapshot_id())
                        .field("Created", when(volume.create_time()))
                        .field("Attached to", attachments),
                    tags(volume.tags()),
                ],
            })
        }
        Kind::Ec2Addresses => {
            let output = client
                .describe_addresses()
                .allocation_ids(&item.id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let address = output
                .addresses()
                .first()
                .ok_or_else(|| BackendError::Other(format!("address {} not found", item.id)))?;
            Ok(Details {
                sections: vec![
                    Section::new("Elastic IP")
                        .field_opt("Public IP", address.public_ip())
                        .field_opt("Allocation", address.allocation_id())
                        .field_opt("Association", address.association_id())
                        .field_opt("Instance", address.instance_id())
                        .field_opt("Network interface", address.network_interface_id())
                        .field_opt("Private IP", address.private_ip_address()),
                    tags(address.tags()),
                ],
            })
        }
        Kind::Ec2SecurityGroups => {
            let output = client
                .describe_security_groups()
                .group_ids(&item.id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let group = output.security_groups().first().ok_or_else(|| {
                BackendError::Other(format!("security group {} not found", item.id))
            })?;
            let rules = |permissions: &[IpPermission]| {
                permissions
                    .iter()
                    .flat_map(|permission| {
                        let protocol = match permission.ip_protocol().unwrap_or_default() {
                            "-1" => "all".to_owned(),
                            other => other.to_owned(),
                        };
                        let ports = match (permission.from_port(), permission.to_port()) {
                            (Some(from), Some(to)) if from == to && from != -1 => from.to_string(),
                            (Some(from), Some(to)) if from != -1 => format!("{from}-{to}"),
                            _ => "all".to_owned(),
                        };
                        let peers = permission
                            .ip_ranges()
                            .iter()
                            .filter_map(|range| range.cidr_ip().map(ToOwned::to_owned))
                            .chain(
                                permission
                                    .ipv6_ranges()
                                    .iter()
                                    .filter_map(|range| range.cidr_ipv6().map(ToOwned::to_owned)),
                            )
                            .chain(
                                permission
                                    .user_id_group_pairs()
                                    .iter()
                                    .filter_map(|pair| pair.group_id().map(ToOwned::to_owned)),
                            )
                            .collect::<Vec<_>>();
                        peers
                            .into_iter()
                            .map(move |peer| (format!("{protocol} {ports}"), peer))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
            let mut inbound = Section::new("Inbound rules");
            inbound.fields = rules(group.ip_permissions());
            let mut outbound = Section::new("Outbound rules");
            outbound.fields = rules(group.ip_permissions_egress());
            Ok(Details {
                sections: vec![
                    Section::new("Security group")
                        .field_opt("ID", group.group_id())
                        .field_opt("Name", group.group_name())
                        .field_opt("VPC", group.vpc_id())
                        .field_opt("Description", group.description())
                        .field_opt("Owner", group.owner_id()),
                    inbound,
                    outbound,
                    tags(group.tags()),
                ],
            })
        }
        Kind::Ec2SecurityGroupRules => Ok(Details {
            sections: vec![Section {
                title: "Rule".into(),
                fields: item
                    .cells
                    .iter()
                    .zip([
                        "Direction",
                        "Protocol",
                        "Ports",
                        "Source / destination",
                        "Description",
                        "ID",
                    ])
                    .map(|(cell, label)| (label.to_owned(), cell.text.clone()))
                    .filter(|(_, value)| !value.is_empty())
                    .collect(),
            }],
        }),
        _ => Err(BackendError::Other(format!("{kind:?} is no EC2 kind"))),
    }
}

/// Carries out an EC2 action; returns what to tell the user.
pub async fn act(
    client: &Client,
    kind: Kind,
    scope: &Scope,
    item: &Item,
    action: Action,
    inputs: &[String],
    errors: &Errors,
) -> Result<String> {
    let id = item.id.as_str();
    match (kind, action) {
        (Kind::Ec2Instances, Action::Start) => {
            client
                .start_instances()
                .instance_ids(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("Starting {}", item.name))
        }
        (Kind::Ec2Instances, Action::Stop) => {
            client
                .stop_instances()
                .instance_ids(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("Stopping {}", item.name))
        }
        (Kind::Ec2Instances, Action::Reboot) => {
            client
                .reboot_instances()
                .instance_ids(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("Rebooting {}", item.name))
        }
        (Kind::Ec2Instances, Action::Terminate) => {
            client
                .terminate_instances()
                .instance_ids(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("Terminating {}", item.name))
        }
        (Kind::Ec2Volumes, Action::Snapshot) => {
            let output = client
                .create_snapshot()
                .volume_id(id)
                .description(inputs.first().cloned().unwrap_or_default())
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!(
                "Snapshot {} started",
                output.snapshot_id().unwrap_or_default()
            ))
        }
        (Kind::Ec2Volumes, Action::DeleteVolume) => {
            client
                .delete_volume()
                .volume_id(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("Volume {id} deleted"))
        }
        (Kind::Ec2Addresses, Action::Disassociate) => {
            let output = client
                .describe_addresses()
                .allocation_ids(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            let association = output
                .addresses()
                .first()
                .and_then(|address| address.association_id())
                .ok_or_else(|| BackendError::Other(format!("{} is not associated", item.name)))?;
            client
                .disassociate_address()
                .association_id(association)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("{} disassociated", item.name))
        }
        (Kind::Ec2Addresses, Action::Release) => {
            client
                .release_address()
                .allocation_id(id)
                .send()
                .await
                .map_err(|e| errors.sdk(e))?;
            Ok(format!("{} released", item.name))
        }
        (Kind::Ec2SecurityGroups | Kind::Ec2SecurityGroupRules, Action::AddRule) => {
            let group = match (kind, scope) {
                (Kind::Ec2SecurityGroupRules, Scope::SecurityGroup(group)) => group.as_str(),
                _ => id,
            };
            let rule = Rule::parse(inputs)?;
            if rule.egress {
                client
                    .authorize_security_group_egress()
                    .group_id(group)
                    .ip_permissions(rule.permission())
                    .send()
                    .await
                    .map_err(|e| errors.sdk(e))?;
            } else {
                client
                    .authorize_security_group_ingress()
                    .group_id(group)
                    .ip_permissions(rule.permission())
                    .send()
                    .await
                    .map_err(|e| errors.sdk(e))?;
            }
            Ok(format!("Rule added to {group}"))
        }
        (Kind::Ec2SecurityGroupRules, Action::RemoveRule) => {
            let Scope::SecurityGroup(group) = scope else {
                return Err(BackendError::Other(
                    "rules belong to a security group".into(),
                ));
            };
            if item.state.as_deref() == Some("egress") {
                client
                    .revoke_security_group_egress()
                    .group_id(group)
                    .security_group_rule_ids(id)
                    .send()
                    .await
                    .map_err(|e| errors.sdk(e))?;
            } else {
                client
                    .revoke_security_group_ingress()
                    .group_id(group)
                    .security_group_rule_ids(id)
                    .send()
                    .await
                    .map_err(|e| errors.sdk(e))?;
            }
            Ok(format!("Rule {id} removed"))
        }
        _ => Err(BackendError::Other(format!(
            "{action:?} is not possible for {kind:?}"
        ))),
    }
}

/// A rule as typed into the form of [`Action::AddRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub egress: bool,
    /// `tcp`, `udp`, `icmp` or `-1` for all.
    pub protocol: String,
    pub from: i32,
    pub to: i32,
    pub peer: String,
    pub description: Option<String>,
}

impl Rule {
    pub fn parse(inputs: &[String]) -> Result<Self> {
        let invalid = |message: String| BackendError::Other(message);
        let egress = match input(inputs, 0, "Direction")?.to_lowercase().as_str() {
            "in" | "inbound" | "ingress" => false,
            "out" | "outbound" | "egress" => true,
            other => return Err(invalid(format!("direction {other:?}: write in or out"))),
        };
        let protocol = match input(inputs, 1, "Protocol")?.to_lowercase().as_str() {
            "all" | "-1" => "-1".to_owned(),
            protocol @ ("tcp" | "udp" | "icmp" | "icmpv6") => protocol.to_owned(),
            other => {
                return Err(invalid(format!(
                    "protocol {other:?}: write tcp, udp, icmp or all"
                )));
            }
        };
        let ports = input(inputs, 2, "Ports").unwrap_or("all").to_lowercase();
        let (from, to) = if protocol == "-1" || protocol.starts_with("icmp") {
            (-1, -1)
        } else if ports == "all" {
            (0, 65535)
        } else {
            let (from, to) = ports.split_once('-').unwrap_or((&ports, &ports));
            let port = |text: &str| {
                text.trim()
                    .parse::<i32>()
                    .ok()
                    .filter(|port| (0..=65535).contains(port))
                    .ok_or_else(|| {
                        invalid(format!("port {text:?} is not a number from 0 to 65535"))
                    })
            };
            let (from, to) = (port(from)?, port(to)?);
            if from > to {
                return Err(invalid(format!(
                    "ports {ports}: the first must not be larger"
                )));
            }
            (from, to)
        };
        let peer = input(inputs, 3, "Source / destination")?.to_owned();
        if !(peer.starts_with("sg-") || peer.contains('/')) {
            return Err(invalid(format!(
                "{peer:?}: write a CIDR like 203.0.113.7/32 or a security group ID"
            )));
        }
        Ok(Self {
            egress,
            protocol,
            from,
            to,
            peer,
            description: inputs
                .get(4)
                .map(|d| d.trim().to_owned())
                .filter(|d| !d.is_empty()),
        })
    }

    fn permission(&self) -> IpPermission {
        let mut permission = IpPermission::builder()
            .ip_protocol(&self.protocol)
            .from_port(self.from)
            .to_port(self.to);
        let description = self.description.clone();
        permission = if self.peer.starts_with("sg-") {
            permission.user_id_group_pairs(
                UserIdGroupPair::builder()
                    .group_id(&self.peer)
                    .set_description(description)
                    .build(),
            )
        } else if self.peer.contains(':') {
            permission.ipv6_ranges(
                Ipv6Range::builder()
                    .cidr_ipv6(&self.peer)
                    .set_description(description)
                    .build(),
            )
        } else {
            permission.ip_ranges(
                IpRange::builder()
                    .cidr_ip(&self.peer)
                    .set_description(description)
                    .build(),
            )
        };
        permission.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(inputs: &[&str]) -> Result<Rule> {
        Rule::parse(&inputs.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn reads_rules() {
        let https = rule(&["in", "tcp", "443", "0.0.0.0/0", "web"]).unwrap();
        assert_eq!((https.egress, https.from, https.to), (false, 443, 443));
        assert_eq!(https.description.as_deref(), Some("web"));
        let range = rule(&["out", "udp", "8000-8100", "::/0", ""]).unwrap();
        assert_eq!(
            (range.egress, range.from, range.to, range.description),
            (true, 8000, 8100, None)
        );
        let all = rule(&["in", "all", "", "sg-0abc", ""]).unwrap();
        assert_eq!((all.protocol.as_str(), all.from, all.to), ("-1", -1, -1));
        assert_eq!(rule(&["in", "tcp", "all", "10.0.0.0/8"]).unwrap().to, 65535);
    }

    #[test]
    fn snapshots_show_how_far_they_are_and_what_they_are_of() {
        use aws_sdk_ec2::types::SnapshotState;
        let cells = |snapshot: &Snapshot| {
            snapshot_item(snapshot)
                .cells
                .iter()
                .map(|cell| cell.text.clone())
                .collect::<Vec<_>>()
        };
        let done = Snapshot::builder()
            .snapshot_id("snap-1")
            .volume_id("vol-1")
            .volume_size(30)
            .state(SnapshotState::Completed)
            .progress("100%")
            .description("before the upgrade")
            .tags(Tag::builder().key("Name").value("web-root").build())
            .build();
        assert_eq!(
            cells(&done),
            [
                "web-root",
                "snap-1",
                "30 GiB",
                "completed",
                "",
                "vol-1",
                "before the upgrade"
            ]
        );
        assert_eq!(snapshot_item(&done).cells[3].tone, Tone::Good);
        let copying = Snapshot::builder()
            .snapshot_id("snap-2")
            .volume_id("vol-ffffffff")
            .state(SnapshotState::Pending)
            .progress("42%")
            .build();
        let item = snapshot_item(&copying);
        assert_eq!(item.name, "snap-2", "without a Name tag it goes by its ID");
        assert_eq!(item.cells[3].text, "pending 42%");
        assert_eq!(item.cells[5].text, "", "a copy is of no volume");
        assert_eq!(item.state.as_deref(), Some("pending"));
    }

    #[test]
    fn amis_go_by_their_own_name_and_date() {
        use aws_sdk_ec2::types::{ArchitectureValues, ImageState};
        let image = Image::builder()
            .image_id("ami-1")
            .name("web-2026-11-01")
            .state(ImageState::Available)
            .architecture(ArchitectureValues::Arm64)
            .platform_details("Linux/UNIX")
            .creation_date("2026-11-01T03:10:00.000Z")
            .tags(Tag::builder().key("Name").value("ignored").build())
            .build();
        let item = image_item(&image);
        assert_eq!(item.name, "web-2026-11-01");
        assert_eq!(item.cells[4].text, "arm64");
        assert_eq!(
            item.cells[3].sort,
            crate::resource::SortValue::Time("2026-11-01T03:10:00Z".parse().unwrap())
        );
        assert_eq!(date(Some("yesterday")), None);
        let unnamed = Image::builder().image_id("ami-2").build();
        assert_eq!(image_item(&unnamed).name, "ami-2");
    }

    #[test]
    fn snapshots_and_amis_come_newest_first() {
        let at = |seconds: i64| aws_sdk_ec2::primitives::DateTime::from_secs(seconds);
        let snapshot = |id: &str, started: Option<i64>| {
            Snapshot::builder()
                .snapshot_id(id)
                .set_start_time(started.map(at))
                .build()
        };
        let snapshots = [
            snapshot("snap-old", Some(1_000)),
            snapshot("snap-unknown", None),
            snapshot("snap-new", Some(3_000)),
            snapshot("snap-middle", Some(2_000)),
        ];
        let ids = |items: Vec<Item>| items.into_iter().map(|item| item.id).collect::<Vec<_>>();
        assert_eq!(
            ids(snapshot_items(&snapshots)),
            ["snap-new", "snap-middle", "snap-old", "snap-unknown"]
        );
        let image =
            |id: &str, created: &str| Image::builder().image_id(id).creation_date(created).build();
        let images = [
            image("ami-old", "2026-01-01T00:00:00.000Z"),
            image("ami-new", "2026-12-01T00:00:00.000Z"),
            image("ami-unreadable", "soon"),
        ];
        assert_eq!(
            ids(image_items(&images)),
            ["ami-new", "ami-old", "ami-unreadable"]
        );
    }

    #[test]
    fn launch_templates_show_their_versions_and_who_made_them() {
        let template = LaunchTemplate::builder()
            .launch_template_id("lt-1")
            .launch_template_name("web")
            .default_version_number(3)
            .latest_version_number(5)
            .created_by("arn:aws:iam::111122223333:user/alice")
            .build();
        let item = launch_template_item(&template);
        let cells: Vec<&str> = item.cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(cells, ["web", "lt-1", "3", "5", "", "user/alice"]);
        assert_eq!(creator("alice"), "alice");
    }

    #[test]
    fn the_settings_of_a_launch_template_leave_the_user_data_out() {
        use aws_sdk_ec2::types::{
            InstanceType, LaunchTemplateInstanceNetworkInterfaceSpecification,
        };
        let data = ResponseLaunchTemplateData::builder()
            .image_id("ami-1")
            .instance_type(InstanceType::T3Micro)
            .key_name("deploy")
            .security_group_ids("sg-1")
            .network_interfaces(
                LaunchTemplateInstanceNetworkInterfaceSpecification::builder()
                    .subnet_id("subnet-1")
                    .groups("sg-2")
                    .associate_public_ip_address(true)
                    .build(),
            )
            .user_data("cGFzc3dvcmQ9aHVudGVyMg==")
            .build();
        let section = launch_settings(&data);
        let field = |label: &str| {
            section
                .fields
                .iter()
                .find(|(name, _)| name == label)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(field("AMI"), Some("ami-1"));
        assert_eq!(field("Instance type"), Some("t3.micro"));
        assert_eq!(field("Security groups"), Some("sg-1, sg-2"));
        assert_eq!(field("Subnet"), Some("subnet-1"));
        assert_eq!(field("Public IP"), Some("yes"));
        assert_eq!(field("User data"), Some("set"));
        assert!(
            section
                .fields
                .iter()
                .all(|(_, value)| !value.contains("cGFzc3dvcmQ")),
            "what it holds is not shown"
        );
    }

    #[test]
    fn rejects_wrong_rules() {
        assert!(rule(&["sideways", "tcp", "443", "0.0.0.0/0"]).is_err());
        assert!(rule(&["in", "sctp", "443", "0.0.0.0/0"]).is_err());
        assert!(rule(&["in", "tcp", "70000", "0.0.0.0/0"]).is_err());
        assert!(rule(&["in", "tcp", "90-80", "0.0.0.0/0"]).is_err());
        assert!(rule(&["in", "tcp", "443", "everyone"]).is_err());
        assert!(rule(&["in", "tcp", "443"]).is_err());
    }
}
