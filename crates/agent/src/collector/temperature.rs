use sysinfo::Components;

pub fn get_temperature_from_components(components: &Components) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for component in components.iter() {
        if let Some(t) = component.temperature()
            && t > 0.0
            && !t.is_nan()
        {
            sum += t as f64;
            count += 1;
        }
    }
    if count == 0 {
        None
    } else {
        Some(sum / count as f64)
    }
}

#[cfg(test)]
mod tests {
    

}
