use bollard::Docker;
use bollard::models::Volume;
use serverbee_common::docker_types::DockerVolume;

/// Pure mapping from a bollard `Volume` model to our `DockerVolume` DTO.
/// Extracted so the transformation can be unit-tested without a live daemon.
fn map_volume(v: Volume) -> DockerVolume {
    DockerVolume {
        name: v.name,
        driver: v.driver,
        mountpoint: v.mountpoint,
        created_at: v.created_at,
        labels: v.labels,
    }
}

/// List all Docker volumes.
pub async fn list_volumes(docker: &Docker) -> anyhow::Result<Vec<DockerVolume>> {
    let response = docker.list_volumes::<String>(None).await?;
    Ok(response
        .volumes
        .unwrap_or_default()
        .into_iter()
        .map(map_volume)
        .collect())
}
