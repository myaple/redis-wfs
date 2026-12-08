//! XML (POST) request parsing for WFS 1.1.0 and 2.0.0.

use crate::error::{ExceptionCode, WfsError};
use crate::fes;
use crate::request::{
    GetFeatureReq, OutputFormat, QueryReq, Request, StoredQueryReq, Version, negotiate, parse_srs,
    resolve_dft_format,
};
use crate::xml::{Element, NS_WFS, NS_WFS2, parse};

/// Parse an XML-encoded request body.
pub fn parse_xml_request(body: &[u8]) -> Result<Request, WfsError> {
    let root = parse(body).map_err(WfsError::parsing)?;
    let ns_version = match root.ns.as_deref() {
        Some(NS_WFS2) => Some(Version::V200),
        Some(NS_WFS) => Some(Version::V110),
        _ => None,
    };
    if let Some(s) = root.attr("service")
        && !s.eq_ignore_ascii_case("WFS")
    {
        return Err(WfsError::invalid(
            "service",
            format!("unsupported service '{s}'"),
        ));
    }
    let version = match root.attr("version") {
        Some(v) => Version::parse(v)
            .ok_or_else(|| WfsError::invalid("version", format!("unsupported version '{v}'")))?,
        None => ns_version.unwrap_or(Version::V200),
    };
    match root.name.as_str() {
        "GetCapabilities" => {
            let accept = root.child("AcceptVersions").map(|a| {
                a.children_named("Version")
                    .map(|v| v.deep_text())
                    .collect::<Vec<_>>()
                    .join(",")
            });
            let version = match accept {
                Some(a) => negotiate(Some(&a), None)?,
                None => root
                    .attr("version")
                    .and_then(Version::parse)
                    .or(ns_version)
                    .unwrap_or(Version::V200),
            };
            let sections = root
                .child("Sections")
                .map(|s| s.children_named("Section").map(|x| x.deep_text()).collect());
            Ok(Request::GetCapabilities { version, sections })
        }
        "DescribeFeatureType" => {
            let type_names = root
                .children_named("TypeName")
                .map(|t| t.deep_text())
                .collect();
            let output_format = resolve_dft_format(root.attr("outputFormat"), version)?;
            Ok(Request::DescribeFeatureType {
                version,
                type_names,
                output_format,
            })
        }
        "GetFeature" => Ok(Request::GetFeature(parse_get_feature(
            &root, version, false,
        )?)),
        "GetPropertyValue" => Ok(Request::GetPropertyValue(parse_get_feature(
            &root, version, true,
        )?)),
        "ListStoredQueries" => Ok(Request::ListStoredQueries { version }),
        "DescribeStoredQueries" => Ok(Request::DescribeStoredQueries {
            version,
            ids: root
                .children_named("StoredQueryId")
                .map(|t| t.deep_text())
                .collect(),
        }),
        other => Err(WfsError::new(
            ExceptionCode::OperationNotSupported,
            Some(other),
            format!("unsupported operation '{other}'"),
        )),
    }
}

fn parse_u64(root: &Element, attr: &str) -> Result<Option<u64>, WfsError> {
    match root.attr(attr) {
        None => Ok(None),
        Some(v) => {
            v.trim().parse().map(Some).map_err(|_| {
                WfsError::invalid(attr, format!("{attr} must be a non-negative integer"))
            })
        }
    }
}

fn parse_get_feature(
    root: &Element,
    version: Version,
    gpv: bool,
) -> Result<GetFeatureReq, WfsError> {
    let output_format = OutputFormat::resolve(root.attr("outputFormat"), version)?;
    let count = match parse_u64(root, "count")? {
        Some(c) => Some(c),
        None => parse_u64(root, "maxFeatures")?,
    };
    let start_index = parse_u64(root, "startIndex")?.unwrap_or(0);
    let hits = match root
        .attr("resultType")
        .map(|s| s.trim().to_ascii_lowercase())
    {
        None => false,
        Some(r) if r == "results" => false,
        Some(r) if r == "hits" => true,
        Some(r) => {
            return Err(WfsError::invalid(
                "resultType",
                format!("invalid resultType '{r}'"),
            ));
        }
    };
    let value_reference = if gpv {
        Some(
            root.attr("valueReference")
                .ok_or_else(|| WfsError::missing("valueReference"))?
                .to_string(),
        )
    } else {
        None
    };
    let default_crs = version.default_crs();
    let mut queries = Vec::new();
    let mut stored_query = None;
    for q in &root.children {
        match q.name.as_str() {
            "Query" => {
                let tn = q
                    .attr("typeNames")
                    .or_else(|| q.attr("typeName"))
                    .ok_or_else(|| {
                        WfsError::missing(if version == Version::V200 {
                            "typeNames"
                        } else {
                            "typeName"
                        })
                    })?;
                let mut qr = QueryReq::new(
                    tn.split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect(),
                );
                qr.srs_name = parse_srs(q.attr("srsName"))?;
                let qcrs = qr.srs_name.clone().unwrap_or_else(|| default_crs.clone());
                let mut props = Vec::new();
                for c in &q.children {
                    match c.name.as_str() {
                        "PropertyName" => props.push(c.deep_text()),
                        "Filter" => qr.filter = fes::parse_filter(c, &qcrs)?,
                        "SortBy" => qr.sort_by = fes::parse_sort_by(c)?,
                        // FES 2.0 projection clause inside the query
                        "ValueReference" => props.push(c.deep_text()),
                        _ => {}
                    }
                }
                if !props.is_empty() {
                    qr.property_names = Some(props);
                }
                // A query-level srsName also governs geometry literals without one.
                queries.push(qr);
            }
            "StoredQuery" => {
                let id = q
                    .attr("id")
                    .ok_or_else(|| WfsError::missing("id"))?
                    .to_string();
                let params = q
                    .children_named("Parameter")
                    .map(|p| {
                        (
                            p.attr("name").unwrap_or_default().to_string(),
                            p.deep_text(),
                        )
                    })
                    .collect();
                stored_query = Some(StoredQueryReq { id, params });
                queries.push(QueryReq::new(vec![]));
            }
            _ => {}
        }
    }
    if queries.is_empty() {
        return Err(WfsError::missing("Query"));
    }
    Ok(GetFeatureReq {
        version,
        queries,
        stored_query,
        count,
        start_index,
        hits,
        output_format,
        value_reference,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wfs_core::Filter;

    #[test]
    fn get_feature_v2() {
        let x = br#"<wfs:GetFeature service="WFS" version="2.0.0" count="10" startIndex="5" xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:fes="http://www.opengis.net/fes/2.0">
          <wfs:Query typeNames="ns:obs" srsName="EPSG:4326">
            <wfs:PropertyName>speed</wfs:PropertyName>
            <fes:Filter><fes:PropertyIsEqualTo><fes:ValueReference>kind</fes:ValueReference><fes:Literal>ship</fes:Literal></fes:PropertyIsEqualTo></fes:Filter>
            <fes:SortBy><fes:SortProperty><fes:ValueReference>speed</fes:ValueReference><fes:SortOrder>DESC</fes:SortOrder></fes:SortProperty></fes:SortBy>
          </wfs:Query></wfs:GetFeature>"#;
        let Request::GetFeature(g) = parse_xml_request(x).unwrap() else {
            panic!()
        };
        assert_eq!(g.count, Some(10));
        assert_eq!(g.start_index, 5);
        let q = &g.queries[0];
        assert_eq!(q.type_names, vec!["ns:obs"]);
        assert_eq!(
            q.property_names.as_deref(),
            Some(&["speed".to_string()][..])
        );
        assert!(matches!(q.filter, Filter::Compare { .. }));
        assert!(q.sort_by[0].descending);
    }

    #[test]
    fn get_feature_v11_and_stored() {
        let x = br#"<wfs:GetFeature service="WFS" version="1.1.0" maxFeatures="3" resultType="hits" xmlns:wfs="http://www.opengis.net/wfs"><wfs:Query typeName="obs"/></wfs:GetFeature>"#;
        let Request::GetFeature(g) = parse_xml_request(x).unwrap() else {
            panic!()
        };
        assert_eq!(g.version, Version::V110);
        assert!(g.hits);
        assert_eq!(g.count, Some(3));
        let x = br#"<GetFeature xmlns="http://www.opengis.net/wfs/2.0" service="WFS" version="2.0.0"><StoredQuery id="urn:ogc:def:query:OGC-WFS::GetFeatureById"><Parameter name="ID">obs.1</Parameter></StoredQuery></GetFeature>"#;
        let Request::GetFeature(g) = parse_xml_request(x).unwrap() else {
            panic!()
        };
        assert_eq!(g.stored_query.unwrap().param("id"), Some("obs.1"));
    }

    #[test]
    fn caps_negotiation() {
        let x = br#"<GetCapabilities xmlns="http://www.opengis.net/wfs/2.0" xmlns:ows="http://www.opengis.net/ows/1.1" service="WFS"><ows:AcceptVersions><ows:Version>1.1.0</ows:Version></ows:AcceptVersions></GetCapabilities>"#;
        assert_eq!(parse_xml_request(x).unwrap().version(), Version::V110);
        assert!(parse_xml_request(b"<Transaction service=\"WFS\" version=\"2.0.0\"/>").is_err());
    }
}
