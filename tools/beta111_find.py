from pynetdicom import AE,evt
from pynetdicom.sop_class import StudyRootQueryRetrieveInformationModelFind
from pydicom.dataset import Dataset
from fnmatch import fnmatchcase
def handle(event):
    for i,name in enumerate(['Synthetic^Other','Иванов^Тест'],1):
        if not fnmatchcase(name, str(event.identifier.get("PatientName","")) or "*"):
            continue
        d=Dataset()
        d.SpecificCharacterSet="ISO_IR 192"
        d.QueryRetrieveLevel="STUDY"
        d.PatientName=name
        d.StudyInstanceUID=f"1.2.3.{i}"
        d.StudyDate="20261117"
        d.ModalitiesInStudy="CT"
        yield 0xff00,d
ae=AE(ae_title="VOXELQA")
ae.add_supported_context(StudyRootQueryRetrieveInformationModelFind)
ae.start_server(("127.0.0.1",41115),evt_handlers=[(evt.EVT_C_FIND,handle)])
