use std::collections::HashMap;

use bollard::Docker;
use bollard::models::Network;
use serverbee_common::docker_types::DockerNetwork;

/// Pure mapping from a bollard `Network` model to our `DockerNetwork` DTO.
/// Extracted so the transformation can be unit-tested without a live daemon.
fn map_network(n: Network) -> DockerNetwork {
    let containers: HashMap<String, String> = n
        .containers
        .unwrap_or_default()
        .into_iter()
        .map(|(id, info)| {
            let name = info.name.unwrap_or_default();
            (id, name)
        })
        .collect();

    DockerNetwork {
        id: n.id.unwrap_or_default(),
        name: n.name.unwrap_or_default(),
        driver: n.driver.unwrap_or_default(),
        scope: n.scope.unwrap_or_default(),
        containers,
    }
}

/// List all Docker networks.
pub async fn list_networks(docker: &Docker) -> anyhow::Result<Vec<DockerNetwork>> {
    let networks = docker.list_networks::<String>(None).await?;
    Ok(networks.into_iter().map(map_network).collect())
}

#[cfg(test)]
mod tests {
    
    

}
