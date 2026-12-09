//! Capabilities, DescribeFeatureType and stored-query documents.

use std::fmt::Write;

use wfs_core::FeatureTypeDef;

use crate::encode::push_f64;
use crate::meta::ServiceMetadata;
use crate::request::{GET_FEATURE_BY_ID, OutputFormat, Version};
use crate::xml::{escape, escape_into};

const COMPARISON_11: &[&str] = &[
    "LessThan",
    "GreaterThan",
    "LessThanEqualTo",
    "GreaterThanEqualTo",
    "EqualTo",
    "NotEqualTo",
    "Like",
    "Between",
    "NullCheck",
];
const COMPARISON_20: &[&str] = &[
    "PropertyIsEqualTo",
    "PropertyIsNotEqualTo",
    "PropertyIsLessThan",
    "PropertyIsGreaterThan",
    "PropertyIsLessThanOrEqualTo",
    "PropertyIsGreaterThanOrEqualTo",
    "PropertyIsLike",
    "PropertyIsNull",
    "PropertyIsNil",
    "PropertyIsBetween",
];
const SPATIAL_OPS: &[&str] = &[
    "BBOX",
    "Intersects",
    "Disjoint",
    "Within",
    "Contains",
    "Equals",
    "DWithin",
    "Beyond",
];
const TEMPORAL_OPS: &[&str] = &["After", "Before", "During", "TEquals", "AnyInteracts"];

fn kw(out: &mut String, ns: &str, keywords: &[String]) {
    if keywords.is_empty() {
        return;
    }
    let _ = write!(out, "<{ns}:Keywords>");
    for k in keywords {
        let _ = write!(out, "<{ns}:Keyword>{}</{ns}:Keyword>", escape(k));
    }
    let _ = write!(out, "</{ns}:Keywords>");
}

fn service_identification(out: &mut String, m: &ServiceMetadata, v: Version) {
    out.push_str("<ows:ServiceIdentification>");
    let _ = write!(
        out,
        "<ows:Title>{}</ows:Title><ows:Abstract>{}</ows:Abstract>",
        escape(&m.title),
        escape(&m.abstract_)
    );
    kw(out, "ows", &m.keywords);
    out.push_str("<ows:ServiceType>WFS</ows:ServiceType>");
    match v {
        Version::V200 => out.push_str("<ows:ServiceTypeVersion>2.0.0</ows:ServiceTypeVersion><ows:ServiceTypeVersion>1.1.0</ows:ServiceTypeVersion>"),
        Version::V110 => out.push_str("<ows:ServiceTypeVersion>1.1.0</ows:ServiceTypeVersion>"),
    }
    let _ = write!(
        out,
        "<ows:Fees>{}</ows:Fees><ows:AccessConstraints>{}</ows:AccessConstraints>",
        escape(&m.fees),
        escape(&m.access_constraints)
    );
    out.push_str("</ows:ServiceIdentification>");
    out.push_str("<ows:ServiceProvider>");
    let _ = write!(
        out,
        "<ows:ProviderName>{}</ows:ProviderName>",
        escape(&m.provider_name)
    );
    if !m.provider_site.is_empty() {
        let _ = write!(
            out,
            "<ows:ProviderSite xlink:href=\"{}\"/>",
            escape(&m.provider_site)
        );
    }
    out.push_str("<ows:ServiceContact>");
    let _ = write!(
        out,
        "<ows:IndividualName>{}</ows:IndividualName>",
        escape(&m.contact_name)
    );
    if !m.contact_email.is_empty() {
        let _ = write!(
            out,
            "<ows:ContactInfo><ows:Address><ows:ElectronicMailAddress>{}</ows:ElectronicMailAddress></ows:Address></ows:ContactInfo>",
            escape(&m.contact_email)
        );
    }
    out.push_str("</ows:ServiceContact></ows:ServiceProvider>");
}

fn operation(out: &mut String, name: &str, url: &str, params: &[(&str, Vec<&str>)], v: Version) {
    let u = escape(url);
    let _ = write!(
        out,
        "<ows:Operation name=\"{name}\"><ows:DCP><ows:HTTP><ows:Get xlink:href=\"{u}?\"/><ows:Post xlink:href=\"{u}\"/></ows:HTTP></ows:DCP>"
    );
    for (p, vals) in params {
        let _ = write!(out, "<ows:Parameter name=\"{p}\">");
        if v == Version::V200 {
            out.push_str("<ows:AllowedValues>");
        }
        for val in vals {
            let _ = write!(out, "<ows:Value>{}</ows:Value>", escape(val));
        }
        if v == Version::V200 {
            out.push_str("</ows:AllowedValues>");
        }
        out.push_str("</ows:Parameter>");
    }
    out.push_str("</ows:Operation>");
}

fn constraint(out: &mut String, name: &str, value: &str) {
    let _ = write!(
        out,
        "<ows:Constraint name=\"{name}\"><ows:NoValues/><ows:DefaultValue>{value}</ows:DefaultValue></ows:Constraint>"
    );
}

fn wgs84_bbox(out: &mut String, def: &FeatureTypeDef) {
    let e = def.extent();
    out.push_str("<ows:WGS84BoundingBox><ows:LowerCorner>");
    push_f64(out, e[0]);
    out.push(' ');
    push_f64(out, e[1]);
    out.push_str("</ows:LowerCorner><ows:UpperCorner>");
    push_f64(out, e[2]);
    out.push(' ');
    push_f64(out, e[3]);
    out.push_str("</ows:UpperCorner></ows:WGS84BoundingBox>");
}

fn wants(sections: &Option<Vec<String>>, name: &str) -> bool {
    match sections {
        None => true,
        Some(s) => {
            s.is_empty()
                || s.iter()
                    .any(|x| x.eq_ignore_ascii_case(name) || x.eq_ignore_ascii_case("All"))
        }
    }
}

/// GetCapabilities document.
pub fn capabilities(
    m: &ServiceMetadata,
    types: &[std::sync::Arc<FeatureTypeDef>],
    url: &str,
    v: Version,
    sections: &Option<Vec<String>>,
    default_count: u64,
) -> String {
    let mut out = String::with_capacity(16 * 1024);
    let p = &m.namespace_prefix;
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    match v {
        Version::V200 => {
            let _ = write!(
                out,
                "<wfs:WFS_Capabilities version=\"2.0.0\" xmlns:wfs=\"http://www.opengis.net/wfs/2.0\" xmlns:ows=\"http://www.opengis.net/ows/1.1\" xmlns:fes=\"http://www.opengis.net/fes/2.0\" xmlns:gml=\"http://www.opengis.net/gml/3.2\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:{p}=\"{}\" xsi:schemaLocation=\"http://www.opengis.net/wfs/2.0 http://schemas.opengis.net/wfs/2.0/wfs.xsd\">",
                escape(&m.namespace_uri)
            );
        }
        Version::V110 => {
            let _ = write!(
                out,
                "<wfs:WFS_Capabilities version=\"1.1.0\" xmlns:wfs=\"http://www.opengis.net/wfs\" xmlns:ows=\"http://www.opengis.net/ows\" xmlns:ogc=\"http://www.opengis.net/ogc\" xmlns:gml=\"http://www.opengis.net/gml\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:{p}=\"{}\" xsi:schemaLocation=\"http://www.opengis.net/wfs http://schemas.opengis.net/wfs/1.1.0/wfs.xsd\">",
                escape(&m.namespace_uri)
            );
        }
    }
    if wants(sections, "ServiceIdentification") || wants(sections, "ServiceProvider") {
        service_identification(&mut out, m, v);
    }
    let formats_v: Vec<&str> = match v {
        Version::V200 => vec![
            OutputFormat::Gml32.mime(),
            "text/xml; subtype=gml/3.2",
            OutputFormat::GeoJson.mime(),
            OutputFormat::FlatGeobuf.mime(),
        ],
        Version::V110 => vec![
            OutputFormat::Gml311.mime(),
            "GML3",
            OutputFormat::GeoJson.mime(),
            OutputFormat::FlatGeobuf.mime(),
        ],
    };
    let dft_formats: Vec<&str> = match v {
        Version::V200 => vec![OutputFormat::Gml32.mime()],
        Version::V110 => vec![OutputFormat::Gml311.mime()],
    };
    let type_names: Vec<String> = types.iter().map(|t| format!("{p}:{}", t.name)).collect();
    if wants(sections, "OperationsMetadata") {
        out.push_str("<ows:OperationsMetadata>");
        let versions = match v {
            Version::V200 => vec!["2.0.0", "1.1.0"],
            Version::V110 => vec!["1.1.0", "2.0.0"],
        };
        operation(
            &mut out,
            "GetCapabilities",
            url,
            &[
                ("AcceptVersions", versions),
                ("AcceptFormats", vec!["text/xml"]),
            ],
            v,
        );
        operation(
            &mut out,
            "DescribeFeatureType",
            url,
            &[("outputFormat", dft_formats.clone())],
            v,
        );
        operation(
            &mut out,
            "GetFeature",
            url,
            &[
                ("outputFormat", formats_v.clone()),
                ("resultType", vec!["results", "hits"]),
            ],
            v,
        );
        if v == Version::V200 {
            operation(
                &mut out,
                "GetPropertyValue",
                url,
                &[("outputFormat", vec![OutputFormat::Gml32.mime()])],
                v,
            );
            operation(&mut out, "ListStoredQueries", url, &[], v);
            operation(&mut out, "DescribeStoredQueries", url, &[], v);
            for (name, val) in [
                ("ImplementsBasicWFS", "TRUE"),
                ("ImplementsTransactionalWFS", "FALSE"),
                ("ImplementsLockingWFS", "FALSE"),
                ("KVPEncoding", "TRUE"),
                ("XMLEncoding", "TRUE"),
                ("SOAPEncoding", "FALSE"),
                ("ImplementsInheritance", "FALSE"),
                ("ImplementsRemoteResolve", "FALSE"),
                ("ImplementsResultPaging", "TRUE"),
                ("ImplementsStandardJoins", "FALSE"),
                ("ImplementsSpatialJoins", "FALSE"),
                ("ImplementsTemporalJoins", "FALSE"),
                ("ImplementsFeatureVersioning", "FALSE"),
                ("ManageStoredQueries", "FALSE"),
            ] {
                constraint(&mut out, name, val);
            }
            constraint(&mut out, "CountDefault", &default_count.to_string());
            out.push_str("<ows:Constraint name=\"QueryExpressions\"><ows:AllowedValues><ows:Value>wfs:Query</ows:Value><ows:Value>wfs:StoredQuery</ows:Value></ows:AllowedValues></ows:Constraint>");
        } else {
            out.push_str("<ows:Parameter name=\"srsName\"><ows:Value>urn:ogc:def:crs:EPSG::4326</ows:Value><ows:Value>EPSG:4326</ows:Value><ows:Value>EPSG:3857</ows:Value></ows:Parameter>");
        }
        out.push_str("</ows:OperationsMetadata>");
    }
    if wants(sections, "FeatureTypeList") {
        out.push_str("<wfs:FeatureTypeList>");
        if v == Version::V110 {
            out.push_str("<wfs:Operations><wfs:Operation>Query</wfs:Operation></wfs:Operations>");
        }
        for (t, qn) in types.iter().zip(&type_names) {
            out.push_str("<wfs:FeatureType>");
            let _ = write!(
                out,
                "<wfs:Name>{}</wfs:Name><wfs:Title>{}</wfs:Title>",
                escape(qn),
                escape(t.title())
            );
            if let Some(a) = &t.abstract_ {
                let _ = write!(out, "<wfs:Abstract>{}</wfs:Abstract>", escape(a));
            }
            kw(&mut out, "ows", &t.keywords);
            match v {
                Version::V200 => out.push_str(
                    "<wfs:DefaultCRS>urn:ogc:def:crs:EPSG::4326</wfs:DefaultCRS><wfs:OtherCRS>urn:ogc:def:crs:EPSG::3857</wfs:OtherCRS>",
                ),
                Version::V110 => out.push_str(
                    "<wfs:DefaultSRS>urn:ogc:def:crs:EPSG::4326</wfs:DefaultSRS><wfs:OtherSRS>urn:ogc:def:crs:EPSG::3857</wfs:OtherSRS>",
                ),
            }
            out.push_str("<wfs:OutputFormats>");
            for f in &formats_v {
                let _ = write!(out, "<wfs:Format>{}</wfs:Format>", escape(f));
            }
            out.push_str("</wfs:OutputFormats>");
            wgs84_bbox(&mut out, t);
            out.push_str("</wfs:FeatureType>");
        }
        out.push_str("</wfs:FeatureTypeList>");
    }
    if wants(sections, "Filter_Capabilities") {
        match v {
            Version::V200 => filter_caps_20(&mut out),
            Version::V110 => filter_caps_11(&mut out),
        }
    }
    out.push_str("</wfs:WFS_Capabilities>\n");
    out
}

fn filter_caps_20(out: &mut String) {
    out.push_str("<fes:Filter_Capabilities><fes:Conformance>");
    for (n, v) in [
        ("ImplementsQuery", "TRUE"),
        ("ImplementsAdHocQuery", "TRUE"),
        ("ImplementsFunctions", "FALSE"),
        ("ImplementsResourceId", "TRUE"),
        ("ImplementsMinStandardFilter", "TRUE"),
        ("ImplementsStandardFilter", "TRUE"),
        ("ImplementsMinSpatialFilter", "TRUE"),
        ("ImplementsSpatialFilter", "FALSE"),
        ("ImplementsMinTemporalFilter", "TRUE"),
        ("ImplementsTemporalFilter", "FALSE"),
        ("ImplementsVersionNav", "FALSE"),
        ("ImplementsSorting", "TRUE"),
        ("ImplementsExtendedOperators", "FALSE"),
        ("ImplementsMinimumXPath", "TRUE"),
        ("ImplementsSchemaElementFunc", "FALSE"),
    ] {
        let _ = write!(
            out,
            "<fes:Constraint name=\"{n}\"><ows:NoValues/><ows:DefaultValue>{v}</ows:DefaultValue></fes:Constraint>"
        );
    }
    out.push_str("</fes:Conformance><fes:Id_Capabilities><fes:ResourceIdentifier name=\"fes:ResourceId\"/></fes:Id_Capabilities>");
    out.push_str("<fes:Scalar_Capabilities><fes:LogicalOperators/><fes:ComparisonOperators>");
    for c in COMPARISON_20 {
        let _ = write!(out, "<fes:ComparisonOperator name=\"{c}\"/>");
    }
    out.push_str("</fes:ComparisonOperators></fes:Scalar_Capabilities><fes:Spatial_Capabilities><fes:GeometryOperands>");
    for g in [
        "gml:Envelope",
        "gml:Point",
        "gml:LineString",
        "gml:Polygon",
        "gml:MultiPoint",
        "gml:MultiCurve",
        "gml:MultiSurface",
    ] {
        let _ = write!(out, "<fes:GeometryOperand name=\"{g}\"/>");
    }
    out.push_str("</fes:GeometryOperands><fes:SpatialOperators>");
    for s in SPATIAL_OPS {
        let _ = write!(out, "<fes:SpatialOperator name=\"{s}\"/>");
    }
    out.push_str("</fes:SpatialOperators></fes:Spatial_Capabilities><fes:Temporal_Capabilities><fes:TemporalOperands><fes:TemporalOperand name=\"gml:TimeInstant\"/><fes:TemporalOperand name=\"gml:TimePeriod\"/></fes:TemporalOperands><fes:TemporalOperators>");
    for t in TEMPORAL_OPS {
        let _ = write!(out, "<fes:TemporalOperator name=\"{t}\"/>");
    }
    out.push_str("</fes:TemporalOperators></fes:Temporal_Capabilities></fes:Filter_Capabilities>");
}

fn filter_caps_11(out: &mut String) {
    out.push_str("<ogc:Filter_Capabilities><ogc:Spatial_Capabilities><ogc:GeometryOperands>");
    for g in ["gml:Envelope", "gml:Point", "gml:LineString", "gml:Polygon"] {
        let _ = write!(out, "<ogc:GeometryOperand>{g}</ogc:GeometryOperand>");
    }
    out.push_str("</ogc:GeometryOperands><ogc:SpatialOperators>");
    for s in SPATIAL_OPS {
        let _ = write!(out, "<ogc:SpatialOperator name=\"{s}\"/>");
    }
    out.push_str("</ogc:SpatialOperators></ogc:Spatial_Capabilities><ogc:Scalar_Capabilities><ogc:LogicalOperators/><ogc:ComparisonOperators>");
    for c in COMPARISON_11 {
        let _ = write!(out, "<ogc:ComparisonOperator>{c}</ogc:ComparisonOperator>");
    }
    out.push_str("</ogc:ComparisonOperators></ogc:Scalar_Capabilities><ogc:Id_Capabilities><ogc:EID/><ogc:FID/></ogc:Id_Capabilities></ogc:Filter_Capabilities>");
}

/// DescribeFeatureType: an XML schema for the requested types.
pub fn describe_feature_type(
    m: &ServiceMetadata,
    types: &[&FeatureTypeDef],
    format: OutputFormat,
) -> String {
    let gml32 = format == OutputFormat::Gml32;
    let (gml_ns, gml_loc, abstract_feature) = if gml32 {
        (
            "http://www.opengis.net/gml/3.2",
            "http://schemas.opengis.net/gml/3.2.1/gml.xsd",
            "gml:AbstractFeature",
        )
    } else {
        (
            "http://www.opengis.net/gml",
            "http://schemas.opengis.net/gml/3.1.1/base/gml.xsd",
            "gml:_Feature",
        )
    };
    let p = &m.namespace_prefix;
    let mut out = String::with_capacity(4096);
    let _ = write!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xsd:schema xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:gml=\"{gml_ns}\" xmlns:{p}=\"{uri}\" targetNamespace=\"{uri}\" elementFormDefault=\"qualified\" version=\"1.0\"><xsd:import namespace=\"{gml_ns}\" schemaLocation=\"{gml_loc}\"/>",
        uri = escape(&m.namespace_uri)
    );
    for t in types {
        let _ = write!(
            out,
            "<xsd:complexType name=\"{n}Type\"><xsd:complexContent><xsd:extension base=\"gml:AbstractFeatureType\"><xsd:sequence>",
            n = t.name
        );
        let _ = write!(
            out,
            "<xsd:element name=\"{}\" type=\"{}\" minOccurs=\"0\" maxOccurs=\"1\" nillable=\"true\"/>",
            t.geometry.name,
            t.geometry.kind.gml_property_type()
        );
        for f in &t.fields {
            let _ = write!(
                out,
                "<xsd:element name=\"{}\" type=\"{}\" minOccurs=\"0\" maxOccurs=\"1\" nillable=\"true\"/>",
                f.name,
                f.ty.xsd_type()
            );
        }
        let _ = write!(
            out,
            "</xsd:sequence></xsd:extension></xsd:complexContent></xsd:complexType><xsd:element name=\"{n}\" type=\"{p}:{n}Type\" substitutionGroup=\"{abstract_feature}\"/>",
            n = t.name
        );
    }
    out.push_str("</xsd:schema>\n");
    out
}

/// ListStoredQueries response.
pub fn list_stored_queries(
    m: &ServiceMetadata,
    types: &[std::sync::Arc<FeatureTypeDef>],
) -> String {
    let mut out = String::new();
    let p = &m.namespace_prefix;
    let _ = write!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<wfs:ListStoredQueriesResponse xmlns:wfs=\"http://www.opengis.net/wfs/2.0\" xmlns:{p}=\"{}\"><wfs:StoredQuery id=\"{GET_FEATURE_BY_ID}\"><wfs:Title>Get feature by identifier</wfs:Title>",
        escape(&m.namespace_uri)
    );
    for t in types {
        let _ = write!(
            out,
            "<wfs:ReturnFeatureType>{p}:{}</wfs:ReturnFeatureType>",
            t.name
        );
    }
    out.push_str("</wfs:StoredQuery></wfs:ListStoredQueriesResponse>\n");
    out
}

/// DescribeStoredQueries response.
pub fn describe_stored_queries(
    m: &ServiceMetadata,
    types: &[std::sync::Arc<FeatureTypeDef>],
) -> String {
    let mut out = String::new();
    let p = &m.namespace_prefix;
    let rt: Vec<String> = types.iter().map(|t| format!("{p}:{}", t.name)).collect();
    let _ = write!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<wfs:DescribeStoredQueriesResponse xmlns:wfs=\"http://www.opengis.net/wfs/2.0\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:{p}=\"{}\"><wfs:StoredQueryDescription id=\"{GET_FEATURE_BY_ID}\"><wfs:Title>Get feature by identifier</wfs:Title><wfs:Abstract>Returns the single feature whose identifier is ID.</wfs:Abstract><wfs:Parameter name=\"ID\" type=\"xsd:string\"/><wfs:QueryExpressionText returnFeatureTypes=\"{}\" language=\"urn:ogc:def:queryLanguage:OGC-WFS::WFSQueryExpression\" isPrivate=\"true\"/></wfs:StoredQueryDescription></wfs:DescribeStoredQueriesResponse>\n",
        escape(&m.namespace_uri),
        escape(&rt.join(" "))
    );
    out
}

/// Escape helper re-exported for the service module.
pub fn esc_into(out: &mut String, s: &str) {
    escape_into(out, s)
}
