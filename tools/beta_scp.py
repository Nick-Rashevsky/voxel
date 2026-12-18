"""Loopback-only test SCP for the ignored beta_dimse test (pynetdicom 3)."""
import time
import os
from pynetdicom import AE, evt
from pynetdicom.sop_class import (
    CTImageStorage, StudyRootQueryRetrieveInformationModelGet,
    StudyRootQueryRetrieveInformationModelMove,
)
from pydicom.dataset import Dataset, FileMetaDataset
from pydicom.uid import ExplicitVRLittleEndian


def instance(n):
    ds = Dataset()
    ds.file_meta = FileMetaDataset()
    ds.file_meta.TransferSyntaxUID = ExplicitVRLittleEndian
    ds.SOPClassUID = CTImageStorage
    ds.SOPInstanceUID = f"1.2.3.4.5.6.{n}"
    ds.StudyInstanceUID = "1.2.3.4.5"
    ds.SeriesInstanceUID = "1.2.3.4.5.6"
    ds.Modality = "CT"
    ds.Rows = ds.Columns = 2
    ds.SamplesPerPixel = 1
    ds.PhotometricInterpretation = "MONOCHROME2"
    ds.BitsAllocated = ds.BitsStored = 16
    ds.HighBit = 15
    ds.PixelRepresentation = 0
    ds.PixelData = bytes(8)
    return ds


def retrieve(event):
    if event.event == evt.EVT_C_MOVE:
        yield "127.0.0.1", 41113
    yield 3
    time.sleep(float(os.environ.get("VOXEL_QA_DELAY", "0.5")))
    for n in (1, 1, 2):
        yield 0xFF00, instance(n)


if __name__ == "__main__":
    ae = AE(ae_title="VOXELQA")
    ae.network_timeout = 360
    ae.dimse_timeout = 360
    ae.add_supported_context(StudyRootQueryRetrieveInformationModelGet)
    ae.add_supported_context(StudyRootQueryRetrieveInformationModelMove)
    ae.add_supported_context(CTImageStorage, scu_role=True, scp_role=True)
    ae.add_requested_context(CTImageStorage)
    ae.start_server(("127.0.0.1", 41112), evt_handlers=[
        (evt.EVT_C_GET, retrieve), (evt.EVT_C_MOVE, retrieve)
    ])
